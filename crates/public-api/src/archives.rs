//! Device-owned acceptance and delivery of provider archive bytes.
//!
//! Edge owns the operation and the immutable request binding. A provider service owns the bytes
//! once they cross its loopback receipt boundary, as well as parsing and completeness.

pub mod deliveries;
mod docs;
mod finalize;
pub mod reaper;
pub mod staging;

use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Response};
use http::HeaderMap;
use platform_core::FailureKind;
use platform_idempotency::{Digest, Outcome};
use platform_identity::{DeviceKind, SessionKind};
use ratatoskr_ai_archive_contracts::platform_receipt::ARCHIVE_MEDIA_TYPE;
use ratatoskr_blob_transfer_contracts::{UploadResumptionToken, UploadSessionRequest};
use uuid::Uuid;

use platform_identity::audit::{self, AuditEvent, AuditOutcome};

use crate::uploads::{self, Slot, Transfer};
use crate::{ApiState, Principal};

pub use docs::{CHUNK_DOC, FINALIZE_DOC, OPEN_DOC, PREPARE_DOC, STATUS_DOC};
pub use finalize::finalize_transfer;

const PREPARE_ROUTE: &str = "/v1/ai-archives/{provider}";
const OPEN_ROUTE: &str = "/v1/ai-archives/{provider}/{operation_id}/uploads";
const CHUNK_ROUTE: &str =
    "/v1/ai-archives/{provider}/{operation_id}/uploads/{token}/chunks/{index}";
const STATUS_ROUTE: &str = "/v1/ai-archives/{provider}/{operation_id}/uploads/{token}/status";
const FINALIZE_ROUTE: &str = "/v1/ai-archives/{provider}/{operation_id}/uploads/{token}/finalize";
const OPERATION_KIND: &str = "ai_archive.import";
const IDEMPOTENCY_KEY: &str = "idempotency-key";

/// Digest-first archive metadata. The body bytes arrive only at the operation-bound upload path.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PrepareArchive {
    /// Lowercase hexadecimal SHA-256 of the exact bytes that will be delivered.
    pub sha256: String,
    /// Exact number of bytes that will be delivered.
    pub byte_size: i64,
}

/// A durable operation plus the only upload path that may deliver its archive.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct ArchivePrepared {
    /// The operation to poll for importer processing and completeness.
    pub operation_id: Uuid,
    /// Edge has durably accepted metadata only; it has not received the archive bytes yet.
    pub status: &'static str,
    /// Relative operation-bound path at which the upload session is opened with `POST`; the chunks
    /// are then sent with `PUT` to the paths that session returns.
    pub upload_path: String,
}

/// The exact request whose bytes the idempotency ledger fingerprints before Edge accepts it.
struct ArchivePreparation {
    provider: String,
    key: String,
    archive: PrepareArchive,
    body: Bytes,
    correlation: String,
}

/// `POST /v1/ai-archives/{provider}`.
pub async fn prepare(
    State(state): State<Arc<ApiState>>,
    Path(provider): Path<String>,
    principal: Principal,
    headers: HeaderMap,
    context: Option<axum::Extension<platform_http::RequestContext>>,
    body: Bytes,
) -> Response {
    if !is_supported_provider(&provider)
        || !state.gateway.has_archive_receiver(&provider)
        || !state.health.archive_provider_ready(&provider)
        || !is_export_agent(&state, principal).await
    {
        return platform_http::reject(FailureKind::NotFound);
    }
    let (key, archive) = match parse(&headers, &body, state.archive_max_bytes) {
        Ok(value) => value,
        Err(kind) => return platform_http::reject(kind),
    };
    accept(
        &state,
        principal,
        ArchivePreparation {
            provider,
            key,
            archive,
            body,
            correlation: crate::correlation_of(context),
        },
    )
    .await
}

/// Write the idempotency reservation, operation, receipt binding and audit event atomically.
#[expect(
    clippy::too_many_lines,
    reason = "the single transaction keeps reservation, operation, binding and audit atomic"
)]
async fn accept(
    state: &ApiState,
    principal: Principal,
    preparation: ArchivePreparation,
) -> Response {
    let ArchivePreparation {
        provider,
        key,
        archive,
        body,
        correlation,
    } = preparation;
    let route = format!("/v1/ai-archives/{provider}");
    let now = jiff::Timestamp::now();
    let pool = state.database.pool();
    let Ok(mut transaction) = pool.begin().await else {
        tracing::error!("archive preparation transaction could not be started");
        return platform_http::reject(FailureKind::RequestTimeout);
    };
    let reservation = match platform_idempotency::reserve(
        &mut transaction,
        principal.user_id,
        &route,
        OPERATION_KIND,
        Digest::of_key(&key),
        Digest::of_body(&body),
        now,
        state.idempotency_ttl,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            tracing::error!(%error, "archive idempotency key could not be reserved");
            return platform_http::reject(FailureKind::RequestTimeout);
        }
    };
    let record_id = match reservation.outcome() {
        Outcome::Proceed(record_id) => record_id,
        Outcome::Replay(operation_id) => return accepted(&provider, operation_id),
        Outcome::Refuse => return platform_http::reject(FailureKind::IdempotencyConflict),
    };
    let declared = u64::try_from(archive.byte_size).unwrap_or(u64::MAX);
    if let Err(kind) = uploads::room(
        state,
        &mut transaction,
        FailureKind::ArchiveStorageFull,
        declared,
    )
    .await
    {
        return platform_http::reject(kind);
    }
    let operation = match platform_operations::accept(
        &mut *transaction,
        principal.user_id,
        OPERATION_KIND,
        &correlation,
        Some(&key),
        platform_operations::archive_service(&provider),
        now,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            tracing::error!(%error, "archive operation could not be accepted");
            return platform_http::reject(FailureKind::RequestTimeout);
        }
    };
    let acceptance = platform_operations::AiArchiveAcceptance {
        operation_id: operation.operation_id,
        owner_user_id: principal.user_id,
        device_id: principal.device_id.unwrap_or_default(),
        provider: provider.clone(),
        sha256: archive.sha256,
        byte_size: archive.byte_size,
        accepted_at: now,
    };
    if let Err(error) =
        platform_operations::record_ai_archive_acceptance(&mut *transaction, &acceptance).await
    {
        tracing::error!(%error, "archive operation binding could not be stored");
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    if let Err(error) = platform_idempotency::complete(
        &mut *transaction,
        record_id,
        Some(operation.operation_id),
        202,
        now,
    )
    .await
    {
        tracing::error!(%error, "archive idempotency record could not be completed");
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    let event = AuditEvent {
        audit_event_id: Uuid::now_v7(),
        actor_user_id: Some(principal.user_id),
        actor_session_id: Some(principal.session_id),
        action: "ai_archive.prepare",
        target_kind: "operation",
        target_id: Some(operation.operation_id),
        outcome: AuditOutcome::Allowed,
        correlation_id: correlation,
    };
    if let Err(error) = audit::record(&mut *transaction, &event, now).await {
        tracing::error!(%error, "archive preparation could not be audited");
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    if let Err(error) = transaction.commit().await {
        tracing::error!(%error, "archive preparation transaction could not be committed");
        return platform_http::reject(FailureKind::RequestTimeout);
    }
    accepted(&provider, operation.operation_id)
}

/// `POST /v1/ai-archives/{provider}/{operation_id}/uploads`.
pub async fn open_transfer(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id)): Path<(String, Uuid)>,
    principal: Principal,
    body: Bytes,
) -> Response {
    if !is_supported_provider(&provider) || !is_export_agent(&state, principal).await {
        return platform_http::reject(FailureKind::NotFound);
    }
    let request: UploadSessionRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return platform_http::reject(FailureKind::InvalidRequest),
    };
    // The receiver accepts only a zip and answers anything else after the whole upload; refusing a
    // session that declares another type up front is the same decision, made before the bytes move.
    if request.media_type.as_str() != ARCHIVE_MEDIA_TYPE {
        return platform_http::reject(FailureKind::InvalidRequest);
    }
    let acceptance =
        match platform_operations::find_ai_archive_acceptance(state.database.pool(), operation_id)
            .await
        {
            Ok(Some(value))
                if value.owner_user_id == principal.user_id
                    && Some(value.device_id) == principal.device_id
                    && value.provider == provider
                    && u64::try_from(value.byte_size).ok() == Some(request.declared_size_bytes)
                    && value.sha256 == request.digest.hex.as_str() =>
            {
                value
            }
            Ok(_) => return platform_http::reject(FailureKind::NotFound),
            Err(error) => {
                tracing::error!(%error, "archive transfer binding could not be read");
                return platform_http::reject(FailureKind::RequestTimeout);
            }
        };
    uploads::open(&state, Slot::Archive(acceptance.operation_id), &request).await
}

/// `PUT /v1/ai-archives/{provider}/{operation_id}/uploads/{token}/chunks/{index}`.
pub async fn put_chunk(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id, token_value, index)): Path<(String, Uuid, String, u32)>,
    principal: Principal,
    body: Bytes,
) -> Response {
    let Some(binding) =
        transfer_binding(&state, principal, &provider, operation_id, &token_value).await
    else {
        return no_session(&state, principal, &provider, operation_id).await;
    };
    let answer = uploads::store_chunk(&state, binding, index, &body).await;
    uploads::unless_cancelled(&state, operation_id, answer).await
}

/// `GET /v1/ai-archives/{provider}/{operation_id}/uploads/{token}/status`.
pub async fn transfer_status(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id, token_value)): Path<(String, Uuid, String)>,
    principal: Principal,
) -> Response {
    let Some(binding) =
        transfer_binding(&state, principal, &provider, operation_id, &token_value).await
    else {
        return no_session(&state, principal, &provider, operation_id).await;
    };
    uploads::status(&state, binding).await
}

/// The answer for a caller without a live session. The device of a cancelled import learns that, and
/// everybody else learns nothing.
async fn no_session(
    state: &ApiState,
    principal: Principal,
    provider: &str,
    operation_id: Uuid,
) -> Response {
    let acceptance =
        platform_operations::find_ai_archive_acceptance(state.database.pool(), operation_id).await;
    let is_own = matches!(acceptance, Ok(Some(value)) if value.owner_user_id == principal.user_id
        && Some(value.device_id) == principal.device_id
        && value.provider == provider);
    let missing = platform_http::reject(FailureKind::NotFound);
    if is_own && is_export_agent(state, principal).await {
        return uploads::unless_cancelled(state, operation_id, missing).await;
    }
    missing
}

pub(super) async fn transfer_binding(
    state: &ApiState,
    principal: Principal,
    provider: &str,
    operation_id: Uuid,
    token_value: &str,
) -> Option<Transfer> {
    if !is_supported_provider(provider) || !is_export_agent(state, principal).await {
        return None;
    }
    let token = UploadResumptionToken::parse(token_value).ok()?;
    let row = sqlx::query(
        "select t.declared_size_bytes, t.chunk_size_bytes, t.expected_chunks, t.digest_sha256,
                t.media_type, t.session_state, t.operation_id, t.capture_key
           from operations.upload_transfers t
           join operations.ai_archive_acceptances a using (operation_id)
          where t.resumption_token = $1 and t.operation_id = $2
            and (t.session_state = 'finalized'
                 or (t.session_state = 'open' and t.expires_at > now()))
            and a.owner_user_id = $3 and a.device_id = $4 and a.provider = $5",
    )
    .bind(token.as_str())
    .bind(operation_id)
    .bind(principal.user_id)
    .bind(principal.device_id?)
    .bind(provider)
    .fetch_optional(state.database.pool())
    .await
    .ok()??;
    Transfer::from_row(token, &row)
}

async fn is_export_agent(state: &ApiState, principal: Principal) -> bool {
    let Some(device_id) = principal.device_id else {
        return false;
    };
    if principal.kind != SessionKind::Device {
        return false;
    }
    matches!(
        platform_identity::device::find_device(state.database.pool(), device_id).await,
        Ok(Some(device)) if device.user_id == principal.user_id && device.is_active() && device.kind == DeviceKind::ExportAgent
    )
}

fn is_supported_provider(provider: &str) -> bool {
    matches!(provider, "chatgpt" | "claude")
}

/// Read the idempotency key and the declaration, or say which client error this is.
///
/// A malformed declaration (no digest, a size of zero or less) is `400`. A well-formed one that
/// declares more than the archive ceiling is `413`: the request is valid and its subject is too
/// large, and a client needs to tell the two apart because only the second is permanent.
fn parse(
    headers: &HeaderMap,
    body: &[u8],
    archive_ceiling: u64,
) -> Result<(String, PrepareArchive), FailureKind> {
    let key = headers
        .get(IDEMPOTENCY_KEY)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 255)
        .ok_or(FailureKind::MissingIdempotencyKey)?
        .to_owned();
    let archive: PrepareArchive =
        serde_json::from_slice(body).map_err(|_| FailureKind::InvalidRequest)?;
    let Ok(declared) = u64::try_from(archive.byte_size) else {
        return Err(FailureKind::InvalidRequest);
    };
    if declared == 0
        || archive.sha256.len() != 64
        || !archive
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(FailureKind::InvalidRequest);
    }
    if declared > archive_ceiling {
        return Err(FailureKind::PayloadTooLarge);
    }
    Ok((key, archive))
}

fn accepted(provider: &str, operation_id: Uuid) -> Response {
    (
        http::StatusCode::ACCEPTED,
        Json(ArchivePrepared {
            operation_id,
            status: "accepted",
            upload_path: format!("/v1/ai-archives/{provider}/{operation_id}/uploads"),
        }),
    )
        .into_response()
}
