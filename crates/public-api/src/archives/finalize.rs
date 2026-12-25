//! Verifying an uploaded archive and delivering it to its receiver.
//!
//! Edge reads the chunks twice and keeps no second copy: once to prove the digest of the whole
//! archive before the importer gets a byte, and once to send them.

use std::path::Path as FilePath;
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
use uuid::Uuid;

use super::deliveries::{Ended, Key};
use super::family::Family;
use super::{Session, transfer_of};
use crate::uploads::{self, Chunk, Transfer, changed, frames, hex_encode, stored_chunks};
use crate::{ApiState, Principal};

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
pub async fn finalize_transfer(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id, token)): Path<(String, Uuid, String)>,
    principal: Principal,
    context: Option<axum::Extension<platform_http::RequestContext>>,
    body: Bytes,
) -> Response {
    let at = Session {
        family: Family::AiArchive,
        provider: &provider,
        operation_id,
        token: &token,
    };
    finalize(state, at, principal, crate::correlation_of(context), &body).await
}

/// Check an archive and deliver it.
///
/// The delivery is a task of its own ([`super::deliveries`]). This request starts it or joins it.
pub(crate) async fn finalize(
    state: Arc<ApiState>,
    at: Session<'_>,
    principal: Principal,
    correlation: String,
    body: &Bytes,
) -> Response {
    match serde_json::from_slice::<UploadFinalizeRequest>(body) {
        Ok(request) if request.resumption_token.as_str() == at.token => {}
        _ => return platform_http::reject(FailureKind::InvalidRequest),
    }
    let owner = match at.family.owner(&state, principal).await {
        Ok(owner) => owner,
        Err(kind) => return platform_http::reject(kind),
    };
    let key = Key {
        token: at.token.to_owned(),
        operation_id: at.operation_id,
        family: at.family,
        owner,
        provider: at.provider.to_owned(),
    };
    // Before the session is read, because a refused one is gone and its answer is not.
    if let Some(answer) = state.archive_deliveries.join(&key).await {
        return answer;
    }
    let binding = match transfer_of(&state, at, principal).await {
        Ok(binding) => binding,
        Err(refusal) => return refusal,
    };
    if binding.finalized {
        return stored_completion(&binding, &key.provider);
    }
    let work = deliver(
        Arc::clone(&state),
        key.clone(),
        principal,
        binding,
        correlation,
    );
    state.archive_deliveries.run(key, work).await
}

/// Give the session enough time for its delivery and for the next try after it, but not more than a
/// day above the longest upload, so that a device cannot hold the disk for good. `false` when the
/// session ended before the delivery began.
async fn keep_session(
    state: &ApiState,
    binding: &Transfer,
    limit: Duration,
) -> Result<bool, sqlx::Error> {
    let time = limit.saturating_mul(2).saturating_add(SESSION_REST);
    sqlx::query(
        "update operations.upload_transfers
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

/// Why an archive does not go to its importer.
enum Stop {
    /// The session cannot go on like this.
    Answer(Ended),
    /// The archive or its session could not be read.
    Unreadable(Box<dyn core::fmt::Display + Send>),
}

fn unreadable<E: core::fmt::Display + Send + 'static>(error: E) -> Stop {
    Stop::Unreadable(Box::new(error))
}

/// The chunks of an archive that is whole and is the one that the device declared. From this point
/// the importer decides how the import ends, and a cancel does not stop it here any more.
async fn verified(
    state: &ApiState,
    key: &Key,
    binding: &Transfer,
    directory: &FilePath,
    limit: Duration,
) -> Result<Arc<Vec<Chunk>>, Stop> {
    let chunks = stored_chunks(state, binding, directory)
        .await
        .map_err(unreadable)?
        .ok_or_else(|| Stop::Answer(platform_http::reject(FailureKind::InvalidRequest).into()))?;
    let chunks = Arc::new(chunks);
    if !keep_session(state, binding, limit)
        .await
        .map_err(unreadable)?
    {
        return Err(Stop::Answer(
            platform_http::reject(FailureKind::NotFound).into(),
        ));
    }
    let computed = tokio::time::timeout(limit, whole_digest(&chunks))
        .await
        .map_err(unreadable)?
        .map_err(unreadable)?;
    let size = chunks
        .iter()
        .fold(0_u64, |sum, chunk| sum.saturating_add(chunk.byte_size));
    if computed != binding.digest_sha256 || size != binding.declared_size_bytes {
        return Err(Stop::Answer(mismatch(state, binding, &computed).await));
    }
    if !platform_operations::hand_over_archive(state.database.pool(), key.operation_id)
        .await
        .map_err(unreadable)?
    {
        return Err(Stop::Answer(
            platform_http::reject(key.family.cancelled()).into(),
        ));
    }
    Ok(chunks)
}

/// Check the whole archive, send it to the importer and record how that ended.
async fn deliver(
    state: Arc<ApiState>,
    key: Key,
    principal: Principal,
    binding: Transfer,
    correlation: String,
) -> Ended {
    let directory = binding.directory(&state);
    let limit = time_limit(binding.declared_size_bytes);
    let chunks = match verified(&state, &key, &binding, &directory, limit).await {
        Ok(chunks) => chunks,
        // A cancel takes the session and the chunks away, also in the middle of the check.
        Err(_) if uploads::is_cancelled(&state, key.operation_id).await => {
            return platform_http::reject(key.family.cancelled()).into();
        }
        Err(Stop::Answer(ended)) => return ended,
        Err(Stop::Unreadable(error)) => {
            // The session stays, and the device can ask again.
            tracing::error!(%error, operation_id = %key.operation_id, "a staged archive could not be read");
            return platform_http::reject(FailureKind::RequestTimeout).into();
        }
    };
    let response = state
        .gateway
        .forward_archive_receipt(crate::gateway::ArchiveReceipt {
            provider: &key.provider,
            receipt_path: key.family.receipt_path(),
            // The device is a claim only where the archive belongs to it.
            principal: Principal {
                device_id: key.owner.device_id,
                ..principal
            },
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
        end_delivery(&state, &binding, &key, &directory).await;
    }
    Ended {
        response,
        is_final_refusal,
    }
}

/// The importer has the archive. The session lives on for a day without its chunks, so a device that
/// asks later gets the result and does not send the archive again.
async fn finalized(state: &ApiState, key: &Key, binding: &Transfer, directory: &FilePath) -> Ended {
    let updated = sqlx::query(
        "update operations.upload_transfers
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
async fn mismatch(state: &ApiState, binding: &Transfer, computed: &str) -> Ended {
    uploads::fail(state, &binding.token).await;
    Ended {
        response: uploads::digest_mismatch(binding, computed),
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
/// session becomes `failed` (its token is dead from then on), the operation fails with the code of its
/// family ([`Family::delivery_failed`]), and the staged bytes are removed. Each step is best effort
/// and logged on failure, because the client already has the receiver's refusal to act on;
/// a step that did not land is picked up by the stale-operation reaper and, for the directory, by the
/// staging reaper (`archives::reaper`, XR-021 R5-04), which removes the directory of every `failed`
/// session on its next sweep.
async fn end_delivery(
    state: &ApiState,
    binding: &Transfer,
    key: &Key,
    directory: &std::path::Path,
) {
    uploads::fail(state, &binding.token).await;
    if let Err(error) = platform_operations::fail_archive_delivery(
        state.database.pool(),
        key.operation_id,
        key.family.delivery_failed(),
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

fn stored_completion(binding: &Transfer, provider: &str) -> Response {
    let owner = match provider {
        "chatgpt" => "ratatoskr-chatgpt",
        "claude" => "ratatoskr-claude-archive",
        "instagram" => "ratatoskr-instagram",
        "threads" => "ratatoskr-threads",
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
