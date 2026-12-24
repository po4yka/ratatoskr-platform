//! Verifying an uploaded archive and delivering it to its receiver.
//!
//! Edge reads the chunks twice and keeps no second copy: once to prove the digest of the whole
//! archive before the importer gets a byte, and once to send them.

use std::path::{Path as FilePath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use platform_core::FailureKind;
use ratatoskr_blob_transfer_contracts::{
    DigestHex, UploadCompletionOutcome, UploadFinalizeRequest, chunk_digest_hex,
};
use sha2::{Digest as _, Sha256};
use sqlx::Row as _;
use tokio::io::AsyncReadExt as _;
use uuid::Uuid;

use super::deliveries::{Ended, Key};
use super::{TransferBinding, hex_encode, is_export_agent, transfer_binding};
use crate::{ApiState, Principal};

/// The size of one frame of the forwarded body.
const FRAME_BYTES: usize = 64 * 1024;

/// The slowest delivery that Edge accepts: 10 MiB each second. The importer writes and hashes the
/// archive on the same disk while Edge reads it, and a solid-state disk that cannot do that is
/// broken or full of other work.
const SLOWEST_BYTES_PER_SECOND: u64 = 10 * 1024 * 1024;

/// The time that every delivery has, whatever its size.
const SHORTEST_LIMIT: Duration = Duration::from_secs(300);

/// How long a session lives after the last thing that Edge did for it. The device waits up to an
/// hour between two tries.
const SESSION_REST: Duration = Duration::from_hours(2);

/// How long the check of an archive, and then its delivery, may take each.
fn time_limit(declared_bytes: u64) -> Duration {
    SHORTEST_LIMIT.saturating_add(Duration::from_secs(
        declared_bytes / SLOWEST_BYTES_PER_SECOND,
    ))
}

/// One stored chunk, as the ledger records it.
struct Chunk {
    path: PathBuf,
    sha256: String,
    byte_size: u64,
}

fn changed() -> std::io::Error {
    std::io::Error::other("a stored chunk is not the one that was acknowledged")
}

/// The chunks as one stream of frames, read as the receiver consumes them. A chunk that no longer
/// has its recorded size is an error, and that breaks the request off: its body never reads as
/// complete at the receiver.
fn frames(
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

/// The SHA-256 of all chunks in their order, after each one passed its own digest and size.
async fn whole_digest(chunks: &Arc<Vec<Chunk>>) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    for index in 0..chunks.len() {
        let chunks = Arc::clone(chunks);
        // One chunk is up to 16 MiB, so its digests do not run on a thread that serves requests.
        hasher = tokio::task::spawn_blocking(move || {
            let chunk = chunks.get(index).ok_or_else(changed)?;
            let bytes = std::fs::read(&chunk.path)?;
            if u64::try_from(bytes.len()).ok() != Some(chunk.byte_size)
                || chunk_digest_hex(&bytes).as_str() != chunk.sha256
            {
                return Err(changed());
            }
            hasher.update(&bytes);
            Ok(hasher)
        })
        .await
        .map_err(std::io::Error::other)??;
    }
    Ok(hex_encode(&hasher.finalize()))
}

/// `POST /v1/ai-archives/{provider}/{operation_id}/uploads/{token}/finalize`.
///
/// The delivery is a task of its own ([`super::deliveries`]). This request starts it or joins it.
pub async fn finalize_transfer(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id, token)): Path<(String, Uuid, String)>,
    principal: Principal,
    context: Option<axum::Extension<platform_http::RequestContext>>,
    body: Bytes,
) -> Response {
    match serde_json::from_slice::<UploadFinalizeRequest>(&body) {
        Ok(request) if request.resumption_token.as_str() == token => {}
        _ => return platform_http::reject(FailureKind::InvalidRequest),
    }
    if !is_export_agent(&state, principal).await {
        return platform_http::reject(FailureKind::NotFound);
    }
    let key = Key {
        token,
        operation_id,
        user_id: principal.user_id,
        device_id: principal.device_id,
        provider,
    };
    // Before the session is read, because a refused one is gone and its answer is not.
    if let Some(answer) = state.archive_deliveries.join(&key).await {
        return answer;
    }
    let Some(binding) =
        transfer_binding(&state, principal, &key.provider, operation_id, &key.token).await
    else {
        return platform_http::reject(FailureKind::NotFound);
    };
    if binding.finalized {
        return stored_completion(&binding, &key.provider);
    }
    let work = deliver(
        Arc::clone(&state),
        key.clone(),
        principal,
        binding,
        crate::correlation_of(context),
    );
    state.archive_deliveries.run(key, work).await
}

/// The stored chunks in their order, or `None` when one is missing.
async fn stored_chunks(
    state: &ApiState,
    binding: &TransferBinding,
    directory: &FilePath,
) -> Result<Option<Vec<Chunk>>, sqlx::Error> {
    let rows = sqlx::query(
        "select chunk_index, sha256, byte_size
           from operations.ai_archive_transfer_chunks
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

/// Give the session enough time for its delivery and for the next try after it, but not more than a
/// day above the longest upload, so that a device cannot hold the disk for good. `false` when the
/// session ended before the delivery began.
async fn keep_session(
    state: &ApiState,
    binding: &TransferBinding,
    limit: Duration,
) -> Result<bool, sqlx::Error> {
    let time = limit.saturating_mul(2).saturating_add(SESSION_REST);
    sqlx::query(
        "update operations.ai_archive_transfers
            set expires_at = greatest(expires_at,
                    least(now() + make_interval(secs => $2), opened_at + interval '8 days'))
          where resumption_token = $1 and session_state = 'open' and expires_at > now()",
    )
    .bind(binding.token.as_str())
    .bind(time.as_secs_f64())
    .execute(state.database.pool())
    .await
    .map(|updated| updated.rows_affected() == 1)
}

/// Check the whole archive, send it to the importer and record how that ended.
async fn deliver(
    state: Arc<ApiState>,
    key: Key,
    principal: Principal,
    binding: TransferBinding,
    correlation: String,
) -> Ended {
    let directory = state.archive_staging_root.join(binding.token.as_str());
    let chunks = match stored_chunks(&state, &binding, &directory).await {
        Ok(Some(chunks)) => Arc::new(chunks),
        Ok(None) => return platform_http::reject(FailureKind::InvalidRequest).into(),
        Err(error) => return unreadable(&key, &error),
    };
    let limit = time_limit(binding.declared_size_bytes);
    match keep_session(&state, &binding, limit).await {
        Ok(true) => {}
        Ok(false) => return platform_http::reject(FailureKind::NotFound).into(),
        Err(error) => return unreadable(&key, &error),
    }
    let computed = match tokio::time::timeout(limit, whole_digest(&chunks)).await {
        Ok(Ok(computed)) => computed,
        Ok(Err(error)) => return unreadable(&key, &error),
        Err(error) => return unreadable(&key, &error),
    };
    let size = chunks
        .iter()
        .fold(0_u64, |sum, chunk| sum.saturating_add(chunk.byte_size));
    if computed != binding.digest_sha256 || size != binding.declared_size_bytes {
        return mismatch(&state, &binding, &computed).await;
    }
    let response = state
        .gateway
        .forward_archive_receipt(crate::gateway::ArchiveReceipt {
            provider: &key.provider,
            principal,
            correlation_id: &correlation,
            operation_id: key.operation_id,
            sha256: &binding.digest_sha256,
            byte_size: binding.declared_size_bytes,
            time_limit: limit,
            body: axum::body::Body::from_stream(frames(chunks)),
        })
        .await;
    if response.status().is_success() {
        return finalized(&state, &key, &binding, &directory).await;
    }
    let is_final_refusal = is_permanent_refusal(response.status());
    if is_final_refusal {
        end_delivery(&state, &binding, key.operation_id, &directory).await;
    }
    Ended {
        response,
        is_final_refusal,
    }
}

/// The archive could not be read. The session stays, and the device can ask again.
fn unreadable(key: &Key, error: &dyn core::fmt::Display) -> Ended {
    tracing::error!(%error, operation_id = %key.operation_id, "a staged archive could not be read");
    platform_http::reject(FailureKind::RequestTimeout).into()
}

/// The importer has the archive. The session lives on for a day without its chunks, so a device that
/// asks later gets the result and does not send the archive again.
async fn finalized(
    state: &ApiState,
    key: &Key,
    binding: &TransferBinding,
    directory: &FilePath,
) -> Ended {
    let updated = sqlx::query(
        "update operations.ai_archive_transfers
            set session_state = 'finalized', expires_at = now() + interval '1 day'
          where resumption_token = $1 and session_state = 'open'",
    )
    .bind(binding.token.as_str())
    .execute(state.database.pool())
    .await;
    if let Err(error) = updated {
        tracing::error!(%error, "a delivered archive could not be recorded");
        return platform_http::reject(FailureKind::RequestTimeout).into();
    }
    // Best effort: a directory that cannot be removed is a leak that the reaper cleans up, not a
    // reason to tell the client that a delivered archive was not delivered.
    if let Err(error) = tokio::fs::remove_dir_all(directory).await {
        tracing::warn!(%error, "the staging directory of a delivered archive could not be removed");
    }
    stored_completion(binding, &key.provider).into()
}

/// The chunks are not the archive that the device declared. The importer gets no request.
async fn mismatch(state: &ApiState, binding: &TransferBinding, computed: &str) -> Ended {
    if let Err(error) = sqlx::query(
        "update operations.ai_archive_transfers set session_state = 'failed'
          where resumption_token = $1 and session_state = 'open'",
    )
    .bind(binding.token.as_str())
    .execute(state.database.pool())
    .await
    {
        tracing::error!(%error, "a transfer with another digest could not be marked failed");
    }
    let (Ok(declared), Ok(computed)) = (
        DigestHex::parse(&binding.digest_sha256),
        DigestHex::parse(computed),
    ) else {
        return platform_http::reject(FailureKind::RequestTimeout).into();
    };
    Ended {
        response: Json(UploadCompletionOutcome::DigestMismatch {
            declared_sha256_hex: declared,
            computed_sha256_hex: computed,
            extensions: ratatoskr_identifiers::Extensions::new(),
        })
        .into_response(),
        is_final_refusal: true,
    }
}

/// Whether a receiver's answer means it will never take this archive: a client error other than
/// the two that say "ask again" (`408`, `429`). A `5xx`, a timeout and Edge's own `502` for an
/// upstream `401` are not permanent, so the client may retry finalize (XR-021 R3-03).
fn is_permanent_refusal(status: http::StatusCode) -> bool {
    status.is_client_error()
        && status != http::StatusCode::REQUEST_TIMEOUT
        && status != http::StatusCode::TOO_MANY_REQUESTS
}

/// End a delivery the receiver refused for good, in the request that learned of it: the transfer
/// session becomes `failed` (its token is dead from then on), the operation fails with
/// `platform.ai_archive.delivery_failed`, and the staged bytes are removed. Each step is best
/// effort and logged on failure, because the client already has the receiver's refusal to act on;
/// a step that did not land is picked up by the stale-operation reaper and, for the directory, by the
/// staging reaper (`archives::reaper`, XR-021 R5-04), which removes the directory of every `failed`
/// session on its next sweep.
async fn end_delivery(
    state: &ApiState,
    binding: &TransferBinding,
    operation_id: Uuid,
    directory: &std::path::Path,
) {
    if let Err(error) = sqlx::query(
        "update operations.ai_archive_transfers set session_state = 'failed'
          where resumption_token = $1 and session_state = 'open'",
    )
    .bind(binding.token.as_str())
    .execute(state.database.pool())
    .await
    {
        tracing::error!(%error, "a refused archive transfer could not be marked failed");
    }
    if let Err(error) = platform_operations::fail_ai_archive_delivery(
        state.database.pool(),
        operation_id,
        jiff::Timestamp::now(),
    )
    .await
    {
        tracing::error!(%error, "a refused archive delivery could not fail its operation");
    }
    if let Err(error) = tokio::fs::remove_dir_all(directory).await {
        tracing::warn!(%error, "the staging directory of a refused archive could not be removed");
    }
}

fn stored_completion(binding: &TransferBinding, provider: &str) -> Response {
    let owner = match provider {
        "chatgpt" => "ratatoskr-chatgpt",
        "claude" => "ratatoskr-claude-archive",
        _ => return platform_http::reject(FailureKind::NotFound),
    };
    let (Ok(owner_service), Ok(hex), Ok(media_type)) = (
        ratatoskr_identifiers::BlobOwner::parse(owner),
        DigestHex::parse(&binding.digest_sha256),
        ratatoskr_identifiers::MediaType::parse(&binding.media_type),
    ) else {
        return platform_http::reject(FailureKind::RequestTimeout);
    };
    Json(UploadCompletionOutcome::Stored {
        blob_ref: ratatoskr_identifiers::BlobRef {
            owner_service,
            digest: ratatoskr_identifiers::ContentDigest {
                algorithm: ratatoskr_identifiers::DigestAlgorithm::Sha256,
                hex,
            },
            media_type,
            length_bytes: binding.declared_size_bytes,
        },
        extensions: ratatoskr_identifiers::Extensions::new(),
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::{Duration, time_limit};

    #[test]
    fn the_time_of_a_delivery_follows_the_size_of_the_archive() {
        assert_eq!(time_limit(1), Duration::from_secs(300));
        // 10 GiB at 10 MiB each second is 1024 seconds.
        assert_eq!(time_limit(10_737_418_240), Duration::from_secs(1324));
    }
}
