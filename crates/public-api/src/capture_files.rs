//! Capturing a file that a client sends (`docs/specs/file-capture.md`).
//!
//! The bytes arrive in chunks, as an archive does ([`crate::uploads`]). When the file is complete,
//! Edge puts it into its own blob root and dispatches the same command as for a stored blob. The
//! extractor reads that root and copies the bytes, and [`sweep`] removes them after the capture.

mod docs;
pub mod store;
pub mod sweep;

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use http::HeaderMap;
use platform_core::FailureKind;
use platform_identity::SessionKind;
use ratatoskr_blob_transfer_contracts::{
    UploadFinalizeRequest, UploadResumptionToken, UploadSessionRequest,
};
use ratatoskr_identifiers::{
    BlobOwner, BlobRef, ContentDigest, DigestAlgorithm, DigestHex, MediaType,
};
use uuid::Uuid;

use crate::intake::{Companion, Intake, Minted, admit};
use crate::uploads::{self, Slot, Transfer};
use crate::{ApiState, Principal, captures};

pub use docs::{CHUNK_DOC, FINALIZE_DOC, OPEN_DOC, STATUS_DOC};
use store::{FileStore, Part};

const OPEN_ROUTE: &str = "/v1/captures/files";
const CHUNK_ROUTE: &str = "/v1/captures/files/{token}/chunks/{index}";
const STATUS_ROUTE: &str = "/v1/captures/files/{token}/status";
const FINALIZE_ROUTE: &str = "/v1/captures/files/{token}/finalize";

/// The one type that the extractor reads from a stored file.
const PDF: &str = "application/pdf";

/// The owner of the blob root, as the command names it.
const BLOB_OWNER: &str = "ratatoskr-platform";

/// The blob store of a caller that may capture a file here.
fn store_for(state: &ApiState, principal: Principal) -> Result<Arc<FileStore>, FailureKind> {
    // The bot has a route of its own, for a file that it stored itself.
    if !matches!(principal.kind, SessionKind::Browser | SessionKind::Device) {
        return Err(FailureKind::Forbidden);
    }
    state
        .capture_files
        .clone()
        .ok_or(FailureKind::UpstreamUnavailable)
}

/// `POST /v1/captures/files`.
pub async fn open(
    State(state): State<Arc<ApiState>>,
    principal: Principal,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match declaration(&state, principal, &headers, &body) {
        Ok((key, request)) => {
            let slot = Slot::Capture {
                user_id: principal.user_id,
                key: &key,
            };
            uploads::open(&state, slot, &request).await
        }
        Err(kind) => platform_http::reject(kind),
    }
}

fn declaration(
    state: &ApiState,
    principal: Principal,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(String, UploadSessionRequest), FailureKind> {
    store_for(state, principal)?;
    let key = captures::idempotency_key(headers)?;
    let request: UploadSessionRequest =
        serde_json::from_slice(body).map_err(|_| FailureKind::InvalidRequest)?;
    if request.media_type.as_str() != PDF {
        return Err(FailureKind::UnsupportedCaptureFile);
    }
    if request.declared_size_bytes > captures::MAX_BLOB_CAPTURE_BYTES {
        return Err(FailureKind::PayloadTooLarge);
    }
    Ok((key, request))
}

/// The session `token` of the caller, or the refusal.
async fn session(
    state: &ApiState,
    principal: Principal,
    token: &str,
) -> Result<Transfer, FailureKind> {
    let token = UploadResumptionToken::parse(token).map_err(|_| FailureKind::NotFound)?;
    let row = sqlx::query(
        "select declared_size_bytes, chunk_size_bytes, expected_chunks, digest_sha256, media_type,
                session_state, operation_id, capture_key
           from operations.upload_transfers
          where resumption_token = $1 and capture_user_id = $2
            and (session_state = 'finalized'
                 or (session_state = 'open' and expires_at > now()))",
    )
    .bind(token.as_str())
    .bind(principal.user_id)
    .fetch_optional(state.database.pool())
    .await
    .map_err(|error| {
        tracing::error!(%error, "a file transfer could not be read");
        FailureKind::RequestTimeout
    })?
    .ok_or(FailureKind::NotFound)?;
    Transfer::from_row(token, &row).ok_or(FailureKind::RequestTimeout)
}

/// `PUT /v1/captures/files/{token}/chunks/{index}`.
pub async fn put_chunk(
    State(state): State<Arc<ApiState>>,
    Path((token, index)): Path<(String, u32)>,
    principal: Principal,
    body: Bytes,
) -> Response {
    let found = match store_for(&state, principal) {
        Ok(_) => session(&state, principal, &token).await,
        Err(kind) => Err(kind),
    };
    match found {
        Ok(binding) => uploads::store_chunk(&state, binding, index, &body).await,
        Err(kind) => platform_http::reject(kind),
    }
}

/// `GET /v1/captures/files/{token}/status`.
pub async fn status(
    State(state): State<Arc<ApiState>>,
    Path(token): Path<String>,
    principal: Principal,
) -> Response {
    let found = match store_for(&state, principal) {
        Ok(_) => session(&state, principal, &token).await,
        Err(kind) => Err(kind),
    };
    match found {
        Ok(binding) => uploads::status(&state, binding).await,
        Err(kind) => platform_http::reject(kind),
    }
}

/// `POST /v1/captures/files/{token}/finalize`.
pub async fn finalize(
    State(state): State<Arc<ApiState>>,
    Path(token): Path<String>,
    principal: Principal,
    context: Option<axum::Extension<platform_http::RequestContext>>,
    body: Bytes,
) -> Response {
    match serde_json::from_slice::<UploadFinalizeRequest>(&body) {
        Ok(request) if request.resumption_token.as_str() == token => {}
        _ => return platform_http::reject(FailureKind::InvalidRequest),
    }
    let correlation = crate::correlation_of(context);
    capture(&state, principal, &token, &correlation)
        .await
        .unwrap_or_else(platform_http::reject)
}

/// Check the whole file, publish it and dispatch its capture.
async fn capture(
    state: &ApiState,
    principal: Principal,
    token: &str,
    correlation: &str,
) -> Result<Response, FailureKind> {
    let store = store_for(state, principal)?;
    let binding = session(state, principal, token).await?;
    if let (true, Some(operation_id)) = (binding.finalized, binding.operation_id) {
        return Ok(captures::accepted(operation_id));
    }
    let directory = binding.directory(state);
    let chunks = uploads::stored_chunks(state, &binding, &directory)
        .await
        .map_err(|error| unreadable(&error))?
        .ok_or(FailureKind::InvalidRequest)?;
    let part = store
        .copy(uploads::frames(Arc::new(chunks)))
        .await
        .map_err(|error| unreadable(&error))?;
    if part.sha256 != binding.digest_sha256 || part.byte_size != binding.declared_size_bytes {
        uploads::fail(state, &binding.token).await;
        remove_chunks(&directory).await;
        return Ok(uploads::digest_mismatch(&binding, &part.sha256));
    }
    // The client says what the file is, and its first bytes decide.
    if !part.is_pdf {
        uploads::fail(state, &binding.token).await;
        remove_chunks(&directory).await;
        return Err(FailureKind::UnsupportedCaptureFile);
    }
    let operation_id = dispatch(state, principal, &binding, &store, &part, correlation).await?;
    remove_chunks(&directory).await;
    Ok(captures::accepted(operation_id))
}

/// The operation, the command, the published file and the end of the session: one transaction.
async fn dispatch(
    state: &ApiState,
    principal: Principal,
    binding: &Transfer,
    store: &FileStore,
    part: &Part,
    correlation: &str,
) -> Result<Uuid, FailureKind> {
    let blob = blob_ref(binding)?;
    let key = binding
        .capture_key
        .as_deref()
        .ok_or(FailureKind::RequestTimeout)?;
    let fingerprint = serde_json::to_vec(&blob).map_err(|_| FailureKind::RequestTimeout)?;
    let intake = Intake {
        route: OPEN_ROUTE,
        kind: captures::OPERATION_KIND,
        audit_action: captures::OPERATION_KIND,
        key,
        fingerprint: &fingerprint,
        correlation,
        reporter: Some(captures::EXTRACTOR_PRODUCER),
    };
    let file = CapturedFile {
        store,
        part,
        token: &binding.token,
    };
    let minted = admit(
        state,
        principal,
        &intake,
        Some(Companion::File(&file)),
        |operation, now| {
            captures::prepare_blob(operation, &principal, &intake, now, &blob).map(Some)
        },
    )
    .await?;
    match minted {
        Minted::Fresh(operation_id) => Ok(operation_id),
        Minted::Replayed(operation_id) => {
            // An earlier session of this key was captured, or another finalize was faster.
            if let Err(error) =
                end_session(state.database.pool(), &binding.token, operation_id).await
            {
                tracing::warn!(%error, "a repeated file transfer could not be ended");
            }
            Ok(operation_id)
        }
    }
}

fn blob_ref(binding: &Transfer) -> Result<BlobRef, FailureKind> {
    let (Ok(owner_service), Ok(hex), Ok(media_type)) = (
        BlobOwner::parse(BLOB_OWNER),
        DigestHex::parse(&binding.digest_sha256),
        MediaType::parse(PDF),
    ) else {
        return Err(FailureKind::RequestTimeout);
    };
    Ok(BlobRef {
        owner_service,
        digest: ContentDigest {
            algorithm: DigestAlgorithm::Sha256,
            hex,
        },
        media_type,
        length_bytes: binding.declared_size_bytes,
    })
}

/// The file of one capture. It becomes readable for the extractor in the transaction that makes the
/// command, so no command names a file that is not there.
pub(crate) struct CapturedFile<'a> {
    store: &'a FileStore,
    part: &'a Part,
    token: &'a UploadResumptionToken,
}

impl CapturedFile<'_> {
    pub(crate) async fn record(
        &self,
        transaction: &mut sqlx::PgTransaction<'_>,
        operation_id: Uuid,
    ) -> Result<(), FailureKind> {
        let recorded: Result<(), sqlx::Error> = async {
            sweep::lock(transaction).await?;
            sqlx::query(
                "insert into operations.capture_files (operation_id, sha256) values ($1, $2)",
            )
            .bind(operation_id)
            .bind(&self.part.sha256)
            .execute(&mut **transaction)
            .await?;
            end_session(&mut **transaction, self.token, operation_id).await
        }
        .await;
        recorded.map_err(|error| {
            tracing::error!(%error, "a captured file could not be recorded");
            FailureKind::RequestTimeout
        })?;
        self.store
            .publish(self.part)
            .await
            .map_err(|error| unreadable(&error))
    }
}

/// The session lives on for a day without its chunks, so a client that lost the answer gets it.
async fn end_session<'e, E>(
    executor: E,
    token: &UploadResumptionToken,
    operation_id: Uuid,
) -> Result<(), sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    sqlx::query(
        "update operations.upload_transfers
            set session_state = 'finalized', operation_id = $2,
                expires_at = now() + interval '1 day'
          where resumption_token = $1 and session_state = 'open'",
    )
    .bind(token.as_str())
    .bind(operation_id)
    .execute(executor)
    .await
    .map(drop)
}

fn unreadable(error: &dyn core::fmt::Display) -> FailureKind {
    tracing::error!(%error, "a file to capture could not be stored");
    FailureKind::RequestTimeout
}

/// Best effort: the reaper removes what stays.
async fn remove_chunks(directory: &std::path::Path) {
    if let Err(error) = tokio::fs::remove_dir_all(directory).await {
        tracing::warn!(%error, "the staging directory of a captured file could not be removed");
    }
}
