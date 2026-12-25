//! The commands the scheduler can publish.
//!
//! A schedule row names a command type and a payload template. Each type here has a contract in
//! `ratatoskr-contracts`, and its occurrence is written as the contract `CommandEnvelope`. A type
//! that is not here is refused when a schedule is registered and by a check in `schema.sql`, so a
//! new type is an edit of this file and of that check.

use jiff::Timestamp;
use ratatoskr_channel_digest_contracts::{
    ChannelDigestScheduleOccurrenceRequested, DigestOccurrenceRef, DigestScheduleRef,
};
use ratatoskr_event_envelope::{
    CommandEnvelope, CommandPayload, EnvelopeSchemaVersion, ProducerName,
};
use ratatoskr_github_contracts::GitHubSyncRequested;
use ratatoskr_identifiers::{
    CommandId, EntityRef, Extensions, OperationId, TenantRef, UserId, WireTimestamp,
};
use uuid::Uuid;

use crate::registration::previous_before;
use crate::{Schedule, SchedulingError};

/// The longest span a digest may cover, which is also how far back a digest occurrence's previous
/// grid point may be.
const DIGEST_MAX_SPAN: jiff::SignedDuration = jiff::SignedDuration::from_hours(7 * 24);

/// A command template that has a contract.
#[derive(Debug)]
pub(crate) enum Template {
    /// `channel_digest.schedule.occurrence_requested.v1`. The scheduler writes the whole payload
    /// from the schedule grid, so the registered object is not read.
    DigestOccurrence,
    /// `github.sync.requested.v1`. The registered object is the payload.
    GitHubSync(GitHubSyncRequested),
}

impl Template {
    /// The template of `command_type`, or `None` when the type has no contract here or `payload`
    /// is not the payload of that contract.
    pub(crate) fn read(command_type: &str, payload: &serde_json::Value) -> Option<Self> {
        match command_type {
            ChannelDigestScheduleOccurrenceRequested::COMMAND_TYPE => {
                payload.is_object().then_some(Self::DigestOccurrence)
            }
            GitHubSyncRequested::COMMAND_TYPE => serde_json::from_value(payload.clone())
                .ok()
                .map(Self::GitHubSync),
            _ => None,
        }
    }

    /// Whether each due time asks for work of its own. A digest covers the window that ends at its
    /// due time, so a time that passed is still owed. A synchronization reads the current state, so
    /// one stands for every time that passed.
    pub(crate) const fn owes_each_due_time(&self) -> bool {
        match self {
            Self::DigestOccurrence => true,
            Self::GitHubSync(_) => false,
        }
    }
}

/// The envelope of one occurrence of `schedule`.
///
/// The occurrence identifier is the command id, so the broker's own de-duplication, the outbox row
/// and the consumer's inbox all collapse a redelivery.
pub(crate) fn occurrence_envelope(
    schedule: &Schedule,
    occurrence_id: Uuid,
    operation_id: Uuid,
    now: Timestamp,
) -> Result<serde_json::Value, SchedulingError> {
    let operation = OperationId(operation_id).as_entity_ref();
    match Template::read(&schedule.command_type, &schedule.payload) {
        Some(Template::GitHubSync(payload)) => envelope(
            schedule,
            occurrence_id,
            operation.clone(),
            operation,
            &payload,
            now,
        ),
        Some(Template::DigestOccurrence) => {
            let payload = digest_occurrence(schedule, occurrence_id)?;
            let aggregate = EntityRef::parse(&format!("schedule-occurrence:{occurrence_id}"))
                .map_err(|_| unusable(schedule, "schedule_id"))?;
            envelope(schedule, occurrence_id, aggregate, operation, &payload, now)
        }
        None => Err(unusable(schedule, "payload")),
    }
}

fn unusable(schedule: &Schedule, column: &'static str) -> SchedulingError {
    SchedulingError::UnusableRow {
        schedule_id: schedule.id,
        column,
    }
}

fn envelope<P: CommandPayload>(
    schedule: &Schedule,
    occurrence_id: Uuid,
    aggregate_id: EntityRef,
    correlation_id: EntityRef,
    payload: &P,
    now: Timestamp,
) -> Result<serde_json::Value, SchedulingError> {
    let serde_json::Value::Object(payload) =
        serde_json::to_value(payload).map_err(|_| unusable(schedule, "payload"))?
    else {
        return Err(unusable(schedule, "payload"));
    };
    let envelope = CommandEnvelope {
        command_id: CommandId(occurrence_id),
        command_type: P::command_type(),
        issued_at: WireTimestamp::from_jiff(now),
        producer: ProducerName::parse(platform_eventing::PLATFORM_PRODUCER)
            .map_err(|_| unusable(schedule, "producer"))?,
        aggregate_id,
        correlation_id,
        causation_id: None,
        tenant_id: Some(TenantRef::of_user(UserId(schedule.owner_user_id))),
        schema_version: EnvelopeSchemaVersion::CURRENT,
        payload,
        extensions: Extensions::new(),
    };
    serde_json::to_value(envelope).map_err(|_| unusable(schedule, "envelope"))
}

/// The payload of a channel-digest occurrence (CONTRACTS.md S08).
///
/// The interval is the schedule's grid, not the clock: `due_at` is the grid point this occurrence is
/// for and `previous_due_at` the one before it, so a scheduler that ran late still asks for the
/// window the schedule meant.
fn digest_occurrence(
    schedule: &Schedule,
    occurrence_id: Uuid,
) -> Result<ChannelDigestScheduleOccurrenceRequested, SchedulingError> {
    let due_at = schedule.next_due_at;
    let previous_due_at = previous_before(&schedule.cron_expression, due_at, DIGEST_MAX_SPAN)
        .ok_or_else(|| unusable(schedule, "cron_expression"))?;
    let payload = ChannelDigestScheduleOccurrenceRequested {
        schedule_ref: DigestScheduleRef::parse(&format!("schedule:{}", schedule.id))
            .map_err(|_| unusable(schedule, "schedule_id"))?,
        occurrence_ref: DigestOccurrenceRef::parse(&format!("schedule-occurrence:{occurrence_id}"))
            .map_err(|_| unusable(schedule, "schedule_id"))?,
        previous_due_at: WireTimestamp::from_jiff(previous_due_at),
        due_at: WireTimestamp::from_jiff(due_at),
        extensions: Extensions::new(),
    };
    payload
        .validate_for_publish()
        .map_err(|_| unusable(schedule, "cron_expression"))?;
    Ok(payload)
}
