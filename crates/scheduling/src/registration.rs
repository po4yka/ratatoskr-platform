//! Domain-service schedule registration.

use std::collections::BTreeSet;
use std::str::FromStr as _;

use jiff::Timestamp;
use jiff_cron::Schedule;
use jiff02::tz::TimeZone;
use platform_eventing::Outcome;
use platform_eventing::{Handler, Incoming};
use platform_identity::{AuditEvent, AuditOutcome};
use platform_persistence::PersistenceError;
use ratatoskr_event_envelope::CommandEnvelope;
use ratatoskr_operation_contracts::PlatformScheduleRegistrationRequested;
use sqlx::PgPool;
use uuid::Uuid;

use crate::SchedulingError;
use crate::command::Template;

/// The command type domains use to register recurring work.
pub const REGISTRATION_COMMAND_TYPE: &str = "platform.schedule.registration_requested.v1";

/// The decision made about a registration payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleRegistration {
    /// The registration was stored.
    Applied,
    /// The registration was refused permanently.
    Rejected,
}

/// Validates and durably applies registrations from named domain services.
#[derive(Debug, Clone)]
pub struct RegistrationHandler {
    allowed: BTreeSet<String>,
}

impl RegistrationHandler {
    /// Build a handler with the deployment's explicitly allowed service producers.
    #[must_use]
    pub fn new(allowed: Vec<String>) -> Self {
        Self {
            allowed: allowed.into_iter().collect(),
        }
    }

    /// Apply one registration in a transaction.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulingError`] when the database or audit trail cannot commit the decision.
    pub async fn register(
        &self,
        pool: &PgPool,
        message: &Incoming,
        now: Timestamp,
    ) -> Result<ScheduleRegistration, SchedulingError> {
        let mut transaction = pool.begin().await.map_err(PersistenceError::Query)?;
        let outcome = self.apply(&mut transaction, message, now).await?;
        transaction
            .commit()
            .await
            .map_err(PersistenceError::Query)?;
        Ok(outcome)
    }

    async fn apply(
        &self,
        transaction: &mut sqlx::PgTransaction<'_>,
        message: &Incoming,
        now: Timestamp,
    ) -> Result<ScheduleRegistration, SchedulingError> {
        let Some(input) = Registration::read(message) else {
            audit(transaction, None, None, AuditOutcome::Denied, message, now).await?;
            return Ok(ScheduleRegistration::Rejected);
        };
        if !self.allowed.contains(&message.producer)
            || message.producer != input.service_name
            || !is_label(&input.service_name)
            || !is_label(&input.name)
            || !is_operation_kind(&input.operation_kind)
            || next_after(&input.cron_expression, now).is_none()
            || Template::read(&input.command_type, &input.payload).is_none()
        {
            audit(transaction, None, None, AuditOutcome::Denied, message, now).await?;
            return Ok(ScheduleRegistration::Rejected);
        }
        let Some(next_due_at) = next_after(&input.cron_expression, now) else {
            return Ok(ScheduleRegistration::Rejected);
        };
        // Every occurrence operation belongs to the owner, so an owner who is not an active user
        // would mint operations for nobody (XR-021 R2-14). Checked in this transaction, before the
        // upsert, and audited like every other refusal.
        let owner_is_active: bool = sqlx::query_scalar(
            "select exists (select 1 from identity.users
                             where user_id = $1 and status = 'active')",
        )
        .bind(input.owner_user_id)
        .fetch_one(&mut **transaction)
        .await
        .map_err(PersistenceError::Query)?;
        if !owner_is_active {
            tracing::warn!(
                class = "schedule_owner_unknown",
                "a schedule registration named an owner that is not an active user",
            );
            audit(transaction, None, None, AuditOutcome::Denied, message, now).await?;
            return Ok(ScheduleRegistration::Rejected);
        }
        // An enabled schedule keeps a time that is already due, so an edit loses no occurrence. A
        // disabled one missed its times on purpose, so it starts again after this registration.
        let schedule_id: Uuid = sqlx::query_scalar(
            "insert into operations.schedules
                (schedule_id, service_name, name, owner_user_id, command_type, operation_kind,
                 payload, cron_expression, next_due_at, enabled, created_at, updated_at)
             values (gen_random_uuid(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10)
             on conflict (service_name, name) do update set
                owner_user_id = excluded.owner_user_id, command_type = excluded.command_type,
                operation_kind = excluded.operation_kind, payload = excluded.payload,
                cron_expression = excluded.cron_expression, enabled = excluded.enabled,
                next_due_at = case when operations.schedules.enabled
                                    and operations.schedules.next_due_at <= $10
                                   then operations.schedules.next_due_at else excluded.next_due_at end,
                updated_at = excluded.updated_at
             returning schedule_id",
        )
        .bind(&input.service_name)
        .bind(&input.name)
        .bind(input.owner_user_id)
        .bind(&input.command_type)
        .bind(&input.operation_kind)
        .bind(&input.payload)
        .bind(&input.cron_expression)
        .bind(to_offset(next_due_at))
        .bind(input.enabled)
        .bind(to_offset(now))
        .fetch_one(&mut **transaction)
        .await
        .map_err(PersistenceError::Query)?;
        audit(
            transaction,
            Some(input.owner_user_id),
            Some(schedule_id),
            AuditOutcome::Allowed,
            message,
            now,
        )
        .await?;
        Ok(ScheduleRegistration::Applied)
    }
}

impl Handler for RegistrationHandler {
    async fn handle(
        &self,
        transaction: &mut sqlx::PgTransaction<'_>,
        message: &Incoming,
        now: Timestamp,
    ) -> Result<Outcome, platform_eventing::EventingError> {
        match self.apply(transaction, message, now).await {
            Ok(ScheduleRegistration::Applied) => Ok(Outcome::Applied),
            Ok(ScheduleRegistration::Rejected) => Ok(Outcome::Rejected),
            Err(error) => Err(platform_eventing::EventingError::Persistence(match error {
                SchedulingError::Persistence(error) => error,
                other => return Err(platform_eventing::EventingError::Bus(other.to_string())),
            })),
        }
    }
}

/// One registration, read from the contract command.
#[derive(Debug)]
struct Registration {
    service_name: String,
    name: String,
    owner_user_id: Uuid,
    cron_expression: String,
    command_type: String,
    operation_kind: String,
    payload: serde_json::Value,
    enabled: bool,
}

impl Registration {
    /// The registration a delivered message carries, or `None` for anything that is not exactly the
    /// contract command: the subject, the whole `CommandEnvelope` and its typed payload are all
    /// checked, and the envelope's producer must be the process the bus says sent it.
    fn read(message: &Incoming) -> Option<Self> {
        if message.subject.as_str() != format!("cmd.{REGISTRATION_COMMAND_TYPE}") {
            return None;
        }
        let bytes = serde_json::to_vec(&message.payload).ok()?;
        let envelope = CommandEnvelope::from_json(&bytes).ok()?;
        if envelope.producer.as_str() != message.producer {
            return None;
        }
        let body: PlatformScheduleRegistrationRequested = envelope.payload_as().ok()?;
        Some(Self {
            service_name: body.service_name.to_string(),
            name: body.name.to_string(),
            owner_user_id: body.owner_user_id.0,
            cron_expression: body.cron_expression.to_string(),
            command_type: body.command_type.to_wire(),
            operation_kind: body.operation_kind.to_string(),
            payload: serde_json::Value::Object(body.payload),
            enabled: body.enabled,
        })
    }
}

fn is_label(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes.iter().enumerate().all(|(index, byte)| {
            if index == 0 {
                byte.is_ascii_lowercase()
            } else {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(*byte, b'_' | b'-')
            }
        })
}

fn is_operation_kind(value: &str) -> bool {
    let segments: Vec<&str> = value.split('.').collect();
    (2..=4).contains(&segments.len())
        && segments.into_iter().all(|segment| {
            let bytes = segment.as_bytes();
            (1..=32).contains(&bytes.len())
                && bytes.iter().enumerate().all(|(index, byte)| {
                    if index == 0 {
                        byte.is_ascii_lowercase()
                    } else {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_'
                    }
                })
        })
}

/// First UTC five-field cron occurrence strictly after `after`.
pub(crate) fn next_after(expression: &str, after: Timestamp) -> Option<Timestamp> {
    if expression.split_whitespace().count() != 5 {
        return None;
    }
    let schedule = Schedule::from_str(&format!("0 {expression} *")).ok()?;
    let after = whole_second_utc(after)?;
    let next = schedule.after(after).next()?;
    Timestamp::from_second(next.timestamp().as_second()).ok()
}

/// The cron grid point strictly before `due`, at most `max_back` earlier.
///
/// A digest covers the span between two grid points, and the digest contract bounds that span at
/// seven days, so a sparse schedule (monthly, yearly) has its "previous" point pulled forward to the
/// bound instead of producing a command the consumer must refuse. `None` for an expression this
/// scheduler cannot evaluate.
pub(crate) fn previous_before(
    expression: &str,
    due: Timestamp,
    max_back: jiff::SignedDuration,
) -> Option<Timestamp> {
    if expression.split_whitespace().count() != 5 {
        return None;
    }
    let schedule = Schedule::from_str(&format!("0 {expression} *")).ok()?;
    let due_at = whole_second_utc(due)?;
    let floor = due.checked_sub(max_back).ok()?;
    let previous = schedule
        .after(due_at)
        .next_back()
        .and_then(|previous| Timestamp::from_second(previous.timestamp().as_second()).ok());
    Some(previous.map_or(floor, |previous| previous.max(floor)))
}

/// `at` in UTC, truncated to the whole second: the cron grid has no sub-second field.
///
/// `jiff-cron` is written against jiff 0.2, so the value it takes is that major's `Zoned`; whole unix
/// seconds are the bridge from this workspace's jiff 1 `Timestamp`.
fn whole_second_utc(at: Timestamp) -> Option<jiff02::Zoned> {
    Some(
        jiff02::Timestamp::from_second(at.as_second())
            .ok()?
            .to_zoned(TimeZone::UTC),
    )
}

/// Deterministic identifier of the occurrence of `schedule_id` due at `due_at`.
///
/// `PostgreSQL` stores timestamps at microsecond precision, so the `UUIDv5` name uses the same
/// precision and survives an edit or a broker redelivery of the same due occurrence.
#[must_use]
pub fn occurrence_id(schedule_id: Uuid, due_at: Timestamp) -> Uuid {
    const OCCURRENCE_NAMESPACE: Uuid = Uuid::from_u128(0x8c1f_4a2e_6d73_4b90_9f21_5e0c_7a48_d3b6);
    let name = format!("{schedule_id}:{}", due_at.as_microsecond());
    Uuid::new_v5(&OCCURRENCE_NAMESPACE, name.as_bytes())
}

async fn audit(
    transaction: &mut sqlx::PgTransaction<'_>,
    owner_user_id: Option<Uuid>,
    schedule_id: Option<Uuid>,
    outcome: AuditOutcome,
    message: &Incoming,
    now: Timestamp,
) -> Result<(), SchedulingError> {
    let correlation_id = message
        .payload
        .get("correlation_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("correlation:unknown")
        .to_owned();
    platform_identity::audit::record(
        &mut **transaction,
        &AuditEvent {
            audit_event_id: Uuid::now_v7(),
            actor_user_id: owner_user_id,
            actor_session_id: None,
            action: "schedule.registration",
            target_kind: "schedule",
            target_id: schedule_id,
            outcome,
            correlation_id,
        },
        now,
    )
    .await
    .map_err(SchedulingError::Persistence)
}

fn to_offset(value: Timestamp) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp_nanos(value.as_nanosecond())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEEK: jiff::SignedDuration = jiff::SignedDuration::from_hours(7 * 24);

    fn at(raw: &str) -> Timestamp {
        raw.parse().expect("a timestamp")
    }

    #[test]
    fn the_previous_grid_point_of_a_daily_cron_is_the_day_before() {
        assert_eq!(
            previous_before("0 6 * * *", at("2026-10-10T06:00:00Z"), WEEK),
            Some(at("2026-10-09T06:00:00Z"))
        );
    }

    #[test]
    fn the_previous_grid_point_is_clamped_to_the_bound() {
        assert_eq!(
            previous_before("0 0 1 1 *", at("2027-01-01T00:00:00Z"), WEEK),
            Some(at("2026-12-25T00:00:00Z"))
        );
    }

    #[test]
    fn an_expression_the_scheduler_cannot_evaluate_has_no_previous_point() {
        assert_eq!(
            previous_before("not a cron", at("2026-10-10T06:00:00Z"), WEEK),
            None
        );
    }

    #[test]
    fn the_previous_grid_point_is_strictly_before_an_off_grid_due_time() {
        assert_eq!(
            previous_before("0 6 * * *", at("2026-10-10T06:30:00Z"), WEEK),
            Some(at("2026-10-10T06:00:00Z"))
        );
    }

    #[test]
    fn the_next_occurrence_is_strictly_after_a_due_time_on_the_grid() {
        assert_eq!(
            next_after("0 3 * * *", at("2026-11-30T03:00:00Z")),
            Some(at("2026-12-01T03:00:00Z"))
        );
    }

    #[test]
    fn the_next_occurrence_ignores_the_fraction_of_a_second() {
        assert_eq!(
            next_after("0 3 * * *", at("2026-11-30T02:59:59.5Z")),
            Some(at("2026-11-30T03:00:00Z"))
        );
    }

    #[test]
    fn the_next_occurrence_of_a_step_expression_is_the_next_step() {
        assert_eq!(
            next_after("*/15 * * * *", at("2026-11-30T10:07:00Z")),
            Some(at("2026-11-30T10:15:00Z"))
        );
    }

    // The day-of-week field counts from Sunday as 1, not as 0. 2026-11-30 is a Monday.
    #[test]
    fn day_of_week_one_is_sunday_and_names_are_accepted() {
        assert_eq!(
            next_after("0 6 * * 1", at("2026-11-30T00:00:00Z")),
            Some(at("2026-12-06T06:00:00Z"))
        );
        assert_eq!(
            next_after("0 6 * * mon", at("2026-11-30T00:00:00Z")),
            Some(at("2026-11-30T06:00:00Z"))
        );
    }

    #[test]
    fn only_five_field_expressions_are_evaluated() {
        let now = at("2026-11-30T00:00:00Z");
        assert_eq!(next_after("0 6 * *", now), None);
        assert_eq!(next_after("0 0 6 * * *", now), None);
        assert_eq!(next_after("0 0 6 * * * 2027", now), None);
    }

    #[test]
    fn an_expression_that_never_occurs_has_no_next_occurrence() {
        assert_eq!(next_after("0 0 31 2 *", at("2026-11-30T00:00:00Z")), None);
    }

    // Each expected instant below is the output of `cron` 0.17.0, the engine before `jiff-cron`,
    // run through the same `next_after` body. `jiff-cron` re-implemented the evaluator, so these
    // rows pin the old behaviour, not the new one. 2026-11-30 is a Monday; 2028 is a leap year;
    // the year field is `*`, which both engines bound at 2100. One row per case, so not formatted.
    #[rustfmt::skip]
    const NEXT_AFTER_AS_CRON_0_17: &[(&str, &str, Option<&str>)] = &[
        // Day of month 29, 30 and 31: a month without that day is skipped.
        ("0 0 29 * *", "2027-01-30T00:00:00Z", Some("2027-03-29T00:00:00Z")),
        ("0 0 29 * *", "2028-01-30T00:00:00Z", Some("2028-02-29T00:00:00Z")),
        ("0 0 30 * *", "2028-01-31T00:00:00Z", Some("2028-03-30T00:00:00Z")),
        ("0 0 31 * *", "2026-11-30T00:00:00Z", Some("2026-12-31T00:00:00Z")),
        ("0 0 31 * *", "2027-01-31T00:00:00Z", Some("2027-03-31T00:00:00Z")),
        ("0 0 31 * *", "2027-03-31T00:00:00Z", Some("2027-05-31T00:00:00Z")),
        ("0 0 29-31 * *", "2027-01-31T00:00:00Z", Some("2027-03-29T00:00:00Z")),
        ("0 0 29-31 * *", "2028-02-01T00:00:00Z", Some("2028-02-29T00:00:00Z")),
        // February 29 occurs only in a leap year; February 30 never.
        ("0 0 29 2 *", "2026-11-30T00:00:00Z", Some("2028-02-29T00:00:00Z")),
        ("0 0 29 2 *", "2028-02-29T00:00:00Z", Some("2032-02-29T00:00:00Z")),
        ("0 0 30 2 *", "2026-11-30T00:00:00Z", None),
        // Day of month AND day of week, not OR. 6 is Friday (Sunday is 1).
        ("0 0 13 * 6", "2026-11-30T00:00:00Z", Some("2027-08-13T00:00:00Z")),
        ("0 0 13 * FRI", "2026-11-30T00:00:00Z", Some("2027-08-13T00:00:00Z")),
        ("0 12 1 * MON", "2026-11-30T00:00:00Z", Some("2027-02-01T12:00:00Z")),
        ("0 0 29 2 MON", "2026-11-30T00:00:00Z", Some("2044-02-29T00:00:00Z")),
        // Month and weekday names, lists and ranges.
        ("0 0 * JAN-MAR *", "2026-11-30T00:00:00Z", Some("2027-01-01T00:00:00Z")),
        ("0 0 1 JAN-MAR *", "2027-01-01T00:00:00Z", Some("2027-02-01T00:00:00Z")),
        ("0 0 1 JAN-MAR *", "2027-03-01T00:00:00Z", Some("2028-01-01T00:00:00Z")),
        ("0 9 * * MON-FRI", "2026-12-04T09:00:00Z", Some("2026-12-07T09:00:00Z")),
        ("0 9 * * MON-FRI", "2026-12-05T12:00:00Z", Some("2026-12-07T09:00:00Z")),
        ("0 9 * * SUN", "2026-11-30T00:00:00Z", Some("2026-12-06T09:00:00Z")),
        ("0 9 * * SUN", "2026-12-06T09:00:00Z", Some("2026-12-13T09:00:00Z")),
        ("0 9 * * SAT,SUN", "2026-12-01T00:00:00Z", Some("2026-12-05T09:00:00Z")),
        ("0 9 * DEC SUN", "2026-12-28T00:00:00Z", Some("2027-12-05T09:00:00Z")),
        // Step values.
        ("*/15 * * * *", "2026-11-30T10:45:00Z", Some("2026-11-30T11:00:00Z")),
        ("*/15 * * * *", "2026-12-31T23:59:59Z", Some("2027-01-01T00:00:00Z")),
        ("1-10/3 * * * *", "2026-11-30T10:07:00Z", Some("2026-11-30T10:10:00Z")),
        ("1-10/3 * * * *", "2026-11-30T10:10:00Z", Some("2026-11-30T11:01:00Z")),
        ("0 1-10/3 * * *", "2026-11-30T10:00:00Z", Some("2026-12-01T01:00:00Z")),
        ("0 0 */10 * *", "2026-11-30T00:00:00Z", Some("2026-12-01T00:00:00Z")),
        ("0 0 1 */5 *", "2026-11-30T00:00:00Z", Some("2027-01-01T00:00:00Z")),
        // The year ceiling: nothing occurs after 2100-12-31T23:59:00Z.
        ("0 0 1 1 *", "2099-12-31T00:00:00Z", Some("2100-01-01T00:00:00Z")),
        ("0 0 1 1 *", "2100-01-01T00:00:00Z", None),
        ("59 23 31 12 *", "2100-12-31T23:58:00Z", Some("2100-12-31T23:59:00Z")),
        ("59 23 31 12 *", "2100-12-31T23:59:00Z", None),
        ("0 0 29 2 *", "2096-02-29T00:00:00Z", None),
        ("0 0 * * *", "2100-12-31T00:00:00Z", None),
        ("0 0 * * *", "2101-01-01T00:00:00Z", None),
    ];

    #[test]
    fn next_after_gives_the_occurrences_of_cron_0_17() {
        for &(expression, after, expected) in NEXT_AFTER_AS_CRON_0_17 {
            assert_eq!(
                next_after(expression, at(after)),
                expected.map(at),
                "next_after({expression:?}, {after})"
            );
        }
    }

    // As above: expected instants from `cron` 0.17.0 through the same `previous_before` body. The
    // bound (in hours) is wide where the row pins the grid point itself and not the clamp.
    #[rustfmt::skip]
    const PREVIOUS_BEFORE_AS_CRON_0_17: &[(&str, &str, i64, &str)] = &[
        // Across a month boundary, a short month included.
        ("0 6 * * *", "2026-12-01T06:00:00Z", 168, "2026-11-30T06:00:00Z"),
        ("0 0 1 * *", "2027-01-01T00:00:00Z", 9600, "2026-12-01T00:00:00Z"),
        ("0 0 31 * *", "2026-12-01T00:00:00Z", 9600, "2026-10-31T00:00:00Z"),
        ("0 0 31 * *", "2027-03-01T00:00:00Z", 9600, "2027-01-31T00:00:00Z"),
        ("0 0 30 * *", "2027-03-01T00:00:00Z", 9600, "2027-01-30T00:00:00Z"),
        ("0 0 29 * *", "2027-03-01T00:00:00Z", 9600, "2027-01-29T00:00:00Z"),
        ("0 0 29 * *", "2028-03-01T00:00:00Z", 9600, "2028-02-29T00:00:00Z"),
        ("0 0 29 2 *", "2028-03-01T00:00:00Z", 48000, "2028-02-29T00:00:00Z"),
        ("0 0 29 2 *", "2027-03-01T00:00:00Z", 48000, "2024-02-29T00:00:00Z"),
        // Across a year boundary.
        ("0 23 * * *", "2027-01-01T00:00:00Z", 168, "2026-12-31T23:00:00Z"),
        ("0 0 31 12 *", "2027-01-01T00:00:00Z", 9600, "2026-12-31T00:00:00Z"),
        ("*/15 * * * *", "2027-01-01T00:00:00Z", 168, "2026-12-31T23:45:00Z"),
        ("1-10/3 * * * *", "2027-01-01T00:00:00Z", 168, "2026-12-31T23:10:00Z"),
        ("0 9 * * MON-FRI", "2027-01-04T09:00:00Z", 168, "2027-01-01T09:00:00Z"),
        ("0 9 * * SUN", "2027-01-01T00:00:00Z", 168, "2026-12-27T09:00:00Z"),
        ("0 0 13 * 6", "2027-01-01T00:00:00Z", 24000, "2026-11-13T00:00:00Z"),
        ("0 0 1 JAN-MAR *", "2027-01-01T00:00:00Z", 9600, "2026-03-01T00:00:00Z"),
        // After the year ceiling, the last occurrence is still found.
        ("0 0 1 1 *", "2101-01-01T00:00:00Z", 9600, "2100-01-01T00:00:00Z"),
    ];

    #[test]
    fn previous_before_gives_the_grid_points_of_cron_0_17() {
        for &(expression, due, bound_hours, expected) in PREVIOUS_BEFORE_AS_CRON_0_17 {
            assert_eq!(
                previous_before(
                    expression,
                    at(due),
                    jiff::SignedDuration::from_hours(bound_hours)
                ),
                Some(at(expected)),
                "previous_before({expression:?}, {due}, {bound_hours}h)"
            );
        }
    }
}
