//! Applying an inbound progress report to the operation projection.
//!
//! This is the consuming half of `ARCHITECTURE.md` S5.1: a domain service reports progress, and
//! Platform maintains the public projection a client polls or streams. Platform consumes only the
//! members it needs — S11.2: "Platform consumes only the fields required to maintain public
//! projections. It does not duplicate complete domain records."

use platform_eventing::Outcome;
use platform_eventing::{EventingError, Handler, Incoming};
use ratatoskr_error_contracts::{ErrorEnvelope, WarningEnvelope};
use ratatoskr_identifiers::WireTimestamp;
use ratatoskr_operation_contracts::{OperationReported, OperationResultRef, OperationStatus};
use uuid::Uuid;

use crate::transition::Transition;

/// Applies `platform.operation.reported.v1`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProgressProjection;

impl Handler for ProgressProjection {
    async fn handle(
        &self,
        transaction: &mut sqlx::PgTransaction<'_>,
        message: &Incoming,
        now: jiff::Timestamp,
    ) -> Result<Outcome, EventingError> {
        let Some(report) = ProgressReport::read(&message.payload) else {
            // A message this build cannot read is recorded as rejected rather than retried: its
            // shape will not improve on redelivery, and the inbox row is what makes it visible.
            return Ok(Outcome::Rejected);
        };

        if !bound_to_its_operation(transaction, message, report.operation_id).await? {
            return Ok(Outcome::Rejected);
        }

        let status_report = crate::StatusReport {
            status: report.status,
            stage: report.stage.as_deref(),
            progress_percent: report.progress_percent,
            message: None,
            reported_at: message
                .payload
                .get("occurred_at")
                .and_then(serde_json::Value::as_str)
                .and_then(|instant| WireTimestamp::parse(instant).ok())
                .map(WireTimestamp::as_jiff),
        };
        let outcome =
            crate::record_report(transaction, report.operation_id, &status_report, now).await;

        let (transition, operation) = match outcome {
            Ok(applied) => applied,
            // Two producers claiming different terminal outcomes is the one case that is an alarm,
            // and it is recorded rather than retried: redelivering will produce the same conflict.
            Err(crate::OperationError::ConflictingOutcome { current, incoming }) => {
                tracing::error!(
                    operation_id = %report.operation_id,
                    current,
                    incoming,
                    "two producers reported different terminal outcomes",
                );
                return Ok(Outcome::Rejected);
            }
            // An event for an operation this Platform does not have is not an error either: it is
            // an event for somebody else's operation, or one already collected.
            Err(crate::OperationError::NotFound) => return Ok(Outcome::Rejected),
            Err(crate::OperationError::Persistence(error)) => {
                return Err(EventingError::Persistence(error));
            }
            Err(error) => {
                tracing::error!(%error, "a progress event could not be applied");
                return Ok(Outcome::Rejected);
            }
        };

        for result in &report.results {
            crate::record_result(&mut **transaction, report.operation_id, result, now)
                .await
                .map_err(|error| match error {
                    crate::OperationError::Persistence(error) => EventingError::Persistence(error),
                    other => EventingError::Bus(other.to_string()),
                })?;
        }

        if let Some(error) = &report.error {
            crate::record_error(transaction, report.operation_id, error, now)
                .await
                .map_err(map_operation_error)?;
        }
        for warning in &report.warnings {
            crate::record_warning(transaction, report.operation_id, warning, now)
                .await
                .map_err(map_operation_error)?;
        }

        match transition {
            Transition::Advance(OperationStatus::Failed) => {
                let code = report.error.as_ref().map(|error| &error.code);
                let message = report.error.as_ref().map(|error| error.message.clone());
                crate::notify::operation_ended_badly(transaction, &operation, code, message, now)
                    .await
                    .map_err(map_operation_error)?;
            }
            Transition::Advance(
                OperationStatus::Succeeded | OperationStatus::PartiallySucceeded,
            ) => {
                crate::notify::operation_ended_well(transaction, report.operation_id)
                    .await
                    .map_err(map_operation_error)?;
            }
            _ => {}
        }

        Ok(match transition {
            Transition::Advance(_) | Transition::Progress => Outcome::Applied,
            Transition::Duplicate | Transition::Stale => Outcome::Skipped,
            // `record_report` cannot return `Conflict` here; it is handled above.
            Transition::Conflict => Outcome::Rejected,
        })
    }
}

/// Whether `message` may be applied to the operation it names: the operation exists, the envelope
/// tenant is its owner and the producer is allowed for its kind (XR-021 R2-02), and an AI-archive
/// operation is reported on its own provider's subject by its own provider's producer.
///
/// Logs only the operation id and a class: the envelope tenant and producer are the claims under
/// test, and the report is never logged.
async fn bound_to_its_operation(
    transaction: &mut sqlx::PgTransaction<'_>,
    message: &Incoming,
    operation_id: Uuid,
) -> Result<bool, EventingError> {
    // An operation Platform does not have is an event for somebody else's operation, or one
    // already collected.
    let Some(operation) = crate::find(&mut **transaction, operation_id)
        .await
        .map_err(map_operation_error)?
    else {
        return Ok(false);
    };
    let envelope_tenant = message
        .payload
        .get("tenant_id")
        .and_then(serde_json::Value::as_str);
    // The acceptance record counts as a binding only when it names this operation's owner. A Data
    // Export has a record too, and its service reports with a tenant on the common subject.
    let binding = crate::find_archive_acceptance(&mut **transaction, operation_id)
        .await
        .map_err(map_operation_error)?
        .filter(|binding| {
            binding.owner_user_id == operation.owner_user_id
                && matches!(
                    crate::authority::producers_for(&operation.kind),
                    Some(crate::authority::Producers::ProviderBound(_))
                )
        });
    if !crate::authority::authorize(
        &operation.kind,
        &message.producer,
        envelope_tenant,
        operation.owner_user_id,
        operation.reporter.as_deref(),
        binding.is_some(),
    ) {
        tracing::warn!(
            %operation_id,
            class = "report_not_authorized",
            "an operation report was rejected",
        );
        return Ok(false);
    }

    if let Some(binding) = binding {
        let expected_subject = format!("evt.ai-archive.{}.operation.reported.v1", binding.provider);
        Ok(message.subject.as_str() == expected_subject
            && crate::archive_service(&binding.provider) == Some(message.producer.as_str()))
    } else {
        Ok(!message.subject.as_str().starts_with("evt.ai-archive."))
    }
}

/// The members Platform reads from a progress report, and no others.
struct ProgressReport {
    operation_id: Uuid,
    status: OperationStatus,
    stage: Option<String>,
    progress_percent: Option<u8>,
    results: Vec<OperationResultRef>,
    error: Option<ErrorEnvelope>,
    warnings: Vec<WarningEnvelope>,
}

impl ProgressReport {
    /// Read the envelope, returning `None` for anything this build cannot act on.
    ///
    /// The contract is the parser: a report with a missing or invalid required field cannot be
    /// applied, and guessing would corrupt the projection.
    fn read(payload: &serde_json::Value) -> Option<Self> {
        let body = payload.get("payload").unwrap_or(payload);
        let report = serde_json::from_value::<OperationReported>(body.clone()).ok()?;
        // A report that contradicts itself (a failure with no error, a success with one, a partial
        // success with nothing to tell) would store a status the public snapshot cannot represent,
        // after which every read of the operation fails. It takes the same path as any report this
        // build cannot read: rejected, recorded in the inbox, status unchanged. Only the operation
        // and the class of the fault are logged, never the report.
        if let Err(error) = report.validate() {
            tracing::warn!(
                operation_id = %report.operation_id.0,
                class = %error,
                "an operation report contradicts itself and was rejected",
            );
            return None;
        }

        Some(Self {
            operation_id: report.operation_id.0,
            status: report.status,
            stage: report.stage.map(String::from),
            progress_percent: report.progress_percent.map(u8::from),
            results: report.results,
            error: report.error,
            warnings: report.warnings,
        })
    }
}

fn map_operation_error(error: crate::OperationError) -> EventingError {
    match error {
        crate::OperationError::Persistence(error) => EventingError::Persistence(error),
        other => EventingError::Bus(other.to_string()),
    }
}
