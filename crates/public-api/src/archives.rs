//! Acceptance and delivery of provider archive bytes: AI archives here, and with the same functions
//! the Data Exports of [`crate::social_exports`].
//!
//! Edge owns the operation and the immutable request binding. A provider service owns the bytes
//! once they cross its loopback receipt boundary, as well as parsing and completeness.

pub mod deliveries;
mod docs;
pub(crate) mod family;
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
use ratatoskr_ai_archive_contracts::platform_receipt::ARCHIVE_MEDIA_TYPE;
use ratatoskr_blob_transfer_contracts::{UploadResumptionToken, UploadSessionRequest};
use uuid::Uuid;

use platform_identity::audit::{self, AuditEvent, AuditOutcome};

use self::family::{Family, Owner};
use crate::uploads::{self, Slot, Transfer};
use crate::{ApiState, Principal};

pub use docs::{CHUNK_DOC, FINALIZE_DOC, OPEN_DOC, PREPARE_DOC, STATUS_DOC};
pub(crate) use finalize::finalize;
pub use finalize::finalize_transfer;

const PREPARE_ROUTE: &str = "/v1/ai-archives/{provider}";
const OPEN_ROUTE: &str = "/v1/ai-archives/{provider}/{operation_id}/uploads";
const CHUNK_ROUTE: &str =
    "/v1/ai-archives/{provider}/{operation_id}/uploads/{token}/chunks/{index}";
const STATUS_ROUTE: &str = "/v1/ai-archives/{provider}/{operation_id}/uploads/{token}/status";
const FINALIZE_ROUTE: &str = "/v1/ai-archives/{provider}/{operation_id}/uploads/{token}/finalize";
/// Every provider whose archives Edge takes for a service.
pub const PROVIDERS: [&str; 4] = ["chatgpt", "claude", "instagram", "threads"];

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
    family: Family,
    owner: Owner,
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
    prepare_archive(
        Family::AiArchive,
        &state,
        provider,
        principal,
        &headers,
        crate::correlation_of(context),
        body,
    )
    .await
}

/// Accept the metadata of one archive.
pub(crate) async fn prepare_archive(
    family: Family,
    state: &ApiState,
    provider: String,
    principal: Principal,
    headers: &HeaderMap,
    correlation: String,
    body: Bytes,
) -> Response {
    if !family.takes(&provider) {
        return platform_http::reject(FailureKind::NotFound);
    }
    let owner = match family.owner(state, principal).await {
        Ok(owner) => owner,
        Err(kind) => return platform_http::reject(kind),
    };
    if !state.takes_archives(&provider) {
        return platform_http::reject(family.not_ready());
    }
    let (key, archive) = match parse(family, headers, &body, family.ceiling(state)) {
        Ok(value) => value,
        Err(kind) => return platform_http::reject(kind),
    };
    accept(
        state,
        principal,
        ArchivePreparation {
            family,
            owner,
            provider,
            key,
            archive,
            body,
            correlation,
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
        family,
        owner,
        provider,
        key,
        archive,
        body,
        correlation,
    } = preparation;
    let route = format!("{}/{provider}", family.base());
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
        family.operation_kind(),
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
        Outcome::Replay(operation_id) => {
            return replayed(&mut transaction, family, owner, &provider, operation_id).await;
        }
        Outcome::Refuse => return platform_http::reject(FailureKind::IdempotencyConflict),
    };
    let declared = u64::try_from(archive.byte_size).unwrap_or(u64::MAX);
    if let Err(kind) = uploads::room(state, &mut transaction, family.storage_full(), declared).await
    {
        return platform_http::reject(kind);
    }
    let operation = match platform_operations::accept(
        &mut *transaction,
        principal.user_id,
        family.operation_kind(),
        &correlation,
        Some(&key),
        platform_operations::archive_service(&provider),
        now,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return platform_http::reject(crate::intake::not_accepted(&error)),
    };
    let acceptance = platform_operations::ArchiveAcceptance {
        operation_id: operation.operation_id,
        owner_user_id: owner.user_id,
        device_id: owner.device_id,
        provider: provider.clone(),
        sha256: archive.sha256,
        byte_size: archive.byte_size,
        accepted_at: now,
    };
    if let Err(error) =
        platform_operations::record_archive_acceptance(&mut *transaction, &acceptance).await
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
        action: family.audit_action(),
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
    accepted(family, &provider, operation.operation_id)
}

/// The answer to a key that is in use. The ledger knows the user and not the device, so a browser and
/// an export agent of one user can meet in it. Neither gets the import of the other.
async fn replayed(
    transaction: &mut sqlx::PgTransaction<'_>,
    family: Family,
    owner: Owner,
    provider: &str,
    operation_id: Uuid,
) -> Response {
    match platform_operations::find_archive_acceptance(&mut **transaction, operation_id).await {
        Ok(Some(first)) if first.device_id.is_some() != owner.device_id.is_some() => {
            platform_http::reject(FailureKind::IdempotencyConflict)
        }
        Ok(_) => accepted(family, provider, operation_id),
        Err(error) => {
            tracing::error!(%error, "archive transfer binding could not be read");
            platform_http::reject(FailureKind::RequestTimeout)
        }
    }
}

/// `POST /v1/ai-archives/{provider}/{operation_id}/uploads`.
pub async fn open_transfer(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id)): Path<(String, Uuid)>,
    principal: Principal,
    body: Bytes,
) -> Response {
    open_archive(
        Family::AiArchive,
        &state,
        &provider,
        operation_id,
        principal,
        &body,
    )
    .await
}

/// Open the session of a prepared archive.
pub(crate) async fn open_archive(
    family: Family,
    state: &ApiState,
    provider: &str,
    operation_id: Uuid,
    principal: Principal,
    body: &Bytes,
) -> Response {
    if !family.takes(provider) {
        return platform_http::reject(FailureKind::NotFound);
    }
    let owner = match family.owner(state, principal).await {
        Ok(owner) => owner,
        Err(kind) => return platform_http::reject(kind),
    };
    let request: UploadSessionRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => return platform_http::reject(FailureKind::InvalidRequest),
    };
    // The receiver accepts only a zip and answers anything else after the whole upload; refusing a
    // session that declares another type up front is the same decision, made before the bytes move.
    if request.media_type.as_str() != ARCHIVE_MEDIA_TYPE {
        return platform_http::reject(FailureKind::InvalidRequest);
    }
    let acceptance =
        platform_operations::find_archive_acceptance(state.database.pool(), operation_id).await;
    match acceptance {
        Ok(Some(value))
            if belongs_to(&value, owner, provider)
                && u64::try_from(value.byte_size).ok() == Some(request.declared_size_bytes)
                && value.sha256 == request.digest.hex.as_str() => {}
        Ok(_) => return platform_http::reject(FailureKind::NotFound),
        Err(error) => {
            tracing::error!(%error, "archive transfer binding could not be read");
            return platform_http::reject(FailureKind::RequestTimeout);
        }
    }
    uploads::open(state, Slot::Archive(family, operation_id), &request).await
}

/// Whether `owner` prepared this archive for `provider`.
fn belongs_to(
    acceptance: &platform_operations::ArchiveAcceptance,
    owner: Owner,
    provider: &str,
) -> bool {
    acceptance.owner_user_id == owner.user_id
        && acceptance.device_id == owner.device_id
        && acceptance.provider == provider
}

/// `PUT /v1/ai-archives/{provider}/{operation_id}/uploads/{token}/chunks/{index}`.
pub async fn put_chunk(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id, token, index)): Path<(String, Uuid, String, u32)>,
    principal: Principal,
    body: Bytes,
) -> Response {
    let at = Session {
        family: Family::AiArchive,
        provider: &provider,
        operation_id,
        token: &token,
    };
    store_archive_chunk(&state, at, principal, index, &body).await
}

/// `GET /v1/ai-archives/{provider}/{operation_id}/uploads/{token}/status`.
pub async fn transfer_status(
    State(state): State<Arc<ApiState>>,
    Path((provider, operation_id, token)): Path<(String, Uuid, String)>,
    principal: Principal,
) -> Response {
    let at = Session {
        family: Family::AiArchive,
        provider: &provider,
        operation_id,
        token: &token,
    };
    archive_status(&state, at, principal).await
}

/// The session that a request names. Nothing about it is checked yet.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Session<'a> {
    pub(crate) family: Family,
    pub(crate) provider: &'a str,
    pub(crate) operation_id: Uuid,
    pub(crate) token: &'a str,
}

/// Store one chunk of an archive.
pub(crate) async fn store_archive_chunk(
    state: &ApiState,
    at: Session<'_>,
    principal: Principal,
    index: u32,
    body: &Bytes,
) -> Response {
    match transfer_of(state, at, principal).await {
        Ok(binding) => {
            let answer = uploads::store_chunk(state, binding, index, body).await;
            uploads::unless_cancelled(state, at.family, at.operation_id, answer).await
        }
        Err(refusal) => refusal,
    }
}

/// Which chunks of an archive are stored.
pub(crate) async fn archive_status(
    state: &ApiState,
    at: Session<'_>,
    principal: Principal,
) -> Response {
    match transfer_of(state, at, principal).await {
        Ok(binding) => uploads::status(state, binding).await,
        Err(refusal) => refusal,
    }
}

/// The live session that a request names, when it belongs to the caller. Otherwise the refusal: the
/// owner of a cancelled import learns that, and everybody else learns nothing.
async fn transfer_of(
    state: &ApiState,
    at: Session<'_>,
    principal: Principal,
) -> Result<Transfer, Response> {
    if !at.family.takes(at.provider) {
        return Err(platform_http::reject(FailureKind::NotFound));
    }
    let owner = at
        .family
        .owner(state, principal)
        .await
        .map_err(platform_http::reject)?;
    if let Some(binding) = live_session(state, at, owner).await {
        return Ok(binding);
    }
    let missing = platform_http::reject(FailureKind::NotFound);
    let acceptance =
        platform_operations::find_archive_acceptance(state.database.pool(), at.operation_id).await;
    match acceptance {
        Ok(Some(value)) if belongs_to(&value, owner, at.provider) => {
            Err(uploads::unless_cancelled(state, at.family, at.operation_id, missing).await)
        }
        _ => Err(missing),
    }
}

async fn live_session(state: &ApiState, at: Session<'_>, owner: Owner) -> Option<Transfer> {
    let token = UploadResumptionToken::parse(at.token).ok()?;
    let row = sqlx::query(
        "select t.declared_size_bytes, t.chunk_size_bytes, t.expected_chunks, t.digest_sha256,
                t.media_type, t.session_state, t.operation_id, t.capture_key
           from operations.upload_transfers t
           join operations.archive_acceptances a using (operation_id)
          where t.resumption_token = $1 and t.operation_id = $2
            and (t.session_state = 'finalized'
                 or (t.session_state = 'open' and t.expires_at > now()))
            and a.owner_user_id = $3 and a.device_id is not distinct from $4 and a.provider = $5",
    )
    .bind(token.as_str())
    .bind(at.operation_id)
    .bind(owner.user_id)
    .bind(owner.device_id)
    .bind(at.provider)
    .fetch_optional(state.database.pool())
    .await
    .ok()??;
    Transfer::from_row(token, &row)
}

/// Read the idempotency key and the declaration, or say which client error this is.
///
/// A malformed declaration (no digest, a size of zero or less) is `400`. A well-formed one that
/// declares more than the archive ceiling is `413`: the request is valid and its subject is too
/// large, and a client needs to tell the two apart because only the second is permanent.
fn parse(
    family: Family,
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
        return Err(family.too_large());
    }
    Ok((key, archive))
}

fn accepted(family: Family, provider: &str, operation_id: Uuid) -> Response {
    (
        http::StatusCode::ACCEPTED,
        Json(ArchivePrepared {
            operation_id,
            status: "accepted",
            upload_path: format!("{}/{provider}/{operation_id}/uploads", family.base()),
        }),
    )
        .into_response()
}
