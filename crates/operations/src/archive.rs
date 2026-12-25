//! The immutable Edge receipt binding for one import of an AI archive or of a social Data Export.

use platform_persistence::PersistenceError;
use ratatoskr_error_contracts::ErrorEnvelope;
use ratatoskr_operation_contracts::OperationStatus;
use sqlx::{PgExecutor, Row as _};
use uuid::Uuid;

use crate::transition::Transition;
use crate::{OperationError, record_error, record_status, to_offset};

/// Edge's immutable binding for one accepted raw archive.
///
/// This is request metadata only. The receiving provider service owns archive bytes, parsing and
/// completeness; Edge keeps the binding so an authenticated client cannot substitute a different
/// provider or digest after it has received a pollable operation identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveAcceptance {
    /// The public operation that owns this upload.
    pub operation_id: Uuid,
    /// The user that may deliver the archive.
    pub owner_user_id: Uuid,
    /// The export-agent device that prepared this operation. A Data Export has none.
    pub device_id: Option<Uuid>,
    /// The bounded provider routing token.
    pub provider: String,
    /// Lowercase SHA-256 of the exact archive bytes.
    pub sha256: String,
    /// Declared number of bytes.
    pub byte_size: i64,
    /// When Edge durably accepted the binding.
    pub accepted_at: jiff::Timestamp,
}

/// The service that imports the archives of `provider`.
#[must_use]
pub fn archive_service(provider: &str) -> Option<&'static str> {
    match provider {
        "chatgpt" => Some("ratatoskr-chatgpt"),
        "claude" => Some("ratatoskr-claude"),
        "instagram" => Some("ratatoskr-instagram"),
        "threads" => Some("ratatoskr-threads"),
        _ => None,
    }
}

/// Persist the immutable metadata that binds an archive delivery to its operation, and record that
/// Platform holds the work until [`hand_over_archive`].
///
/// Call this in the same transaction that created the operation and completed its idempotency
/// reservation. The schema is the final authority for provider, digest and size bounds.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the binding cannot be written.
pub async fn record_archive_acceptance<'e, E>(
    executor: E,
    acceptance: &ArchiveAcceptance,
) -> Result<(), OperationError>
where
    E: PgExecutor<'e>,
{
    sqlx::query(
        "with held as (
             update operations.operations set held_by_platform = true where operation_id = $1)
         insert into operations.archive_acceptances
             (operation_id, owner_user_id, device_id, provider, sha256, byte_size, accepted_at)
         values ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(acceptance.operation_id)
    .bind(acceptance.owner_user_id)
    .bind(acceptance.device_id)
    .bind(&acceptance.provider)
    .bind(&acceptance.sha256)
    .bind(acceptance.byte_size)
    .bind(to_offset(acceptance.accepted_at))
    .execute(executor)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(())
}

/// Read the delivery binding for a prepared archive operation.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the statement fails.
pub async fn find_archive_acceptance<'e, E>(
    executor: E,
    operation_id: Uuid,
) -> Result<Option<ArchiveAcceptance>, OperationError>
where
    E: PgExecutor<'e>,
{
    let row = sqlx::query(
        "select operation_id, owner_user_id, device_id, provider, sha256, byte_size, accepted_at
           from operations.archive_acceptances where operation_id = $1",
    )
    .bind(operation_id)
    .fetch_optional(executor)
    .await
    .map_err(PersistenceError::Query)?;

    row.map(|row| {
        Ok(ArchiveAcceptance {
            operation_id: row
                .try_get("operation_id")
                .map_err(PersistenceError::Query)?,
            owner_user_id: row
                .try_get("owner_user_id")
                .map_err(PersistenceError::Query)?,
            device_id: row.try_get("device_id").map_err(PersistenceError::Query)?,
            provider: row.try_get("provider").map_err(PersistenceError::Query)?,
            sha256: row.try_get("sha256").map_err(PersistenceError::Query)?,
            byte_size: row.try_get("byte_size").map_err(PersistenceError::Query)?,
            accepted_at: crate::from_offset(
                row.try_get("accepted_at")
                    .map_err(PersistenceError::Query)?,
            ),
        })
    })
    .transpose()
}

/// Record that the delivery of an archive starts now, so from here on its importer decides how the
/// import ends. `false` when the operation was cancelled before, and then no byte may go out.
///
/// The statement takes the row lock that [`crate::request_cancellation`] holds for its decision, so
/// of a cancel and a start at the same time exactly one wins.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the statement fails.
pub async fn hand_over_archive<'e, E>(
    executor: E,
    operation_id: Uuid,
) -> Result<bool, OperationError>
where
    E: PgExecutor<'e>,
{
    let updated = sqlx::query(
        "update operations.operations set held_by_platform = false
          where operation_id = $1 and status <> 'cancelled'",
    )
    .bind(operation_id)
    .execute(executor)
    .await
    .map_err(PersistenceError::Query)?;
    Ok(updated.rows_affected() == 1)
}

/// Terminate an archive operation when Edge observed that the configured importer refused delivery.
///
/// `code` names the kind of the archive. The diagnostic is deliberately generic: the importer response
/// may contain provider details, paths or archive content and none belong in Platform's operation
/// projection.
///
/// # Errors
///
/// [`OperationError::Persistence`] if the terminal transition or its diagnostic cannot be stored.
pub async fn fail_archive_delivery(
    pool: &sqlx::PgPool,
    operation_id: Uuid,
    code: &str,
    now: jiff::Timestamp,
) -> Result<(), OperationError> {
    const MESSAGE: &str = "Archive delivery to the importer failed.";

    let mut transaction = pool.begin().await.map_err(PersistenceError::Query)?;
    let (transition, _) = record_status(
        &mut transaction,
        operation_id,
        OperationStatus::Failed,
        Some("delivery"),
        None,
        Some(MESSAGE),
        now,
    )
    .await?;
    if matches!(transition, Transition::Advance(_)) {
        let error = ErrorEnvelope::new(
            ratatoskr_error_contracts::ErrorCode::parse(code)
                .map_err(|error| OperationError::ContractViolation(error.to_string()))?,
            ratatoskr_identifiers::SafeMessage::parse(MESSAGE)
                .map_err(|error| OperationError::ContractViolation(error.to_string()))?,
            true,
        );
        record_error(&mut transaction, operation_id, &error, now).await?;
    }
    transaction
        .commit()
        .await
        .map_err(PersistenceError::Query)?;
    Ok(())
}
