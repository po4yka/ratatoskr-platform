# Schedule registration

How a domain service owns a named cron schedule, and how the scheduler publishes its occurrences. Services see a
command to send and the commands that they receive.

## Registering

- A service sends `cmd.platform.schedule.registration_requested.v1` with the contract payload
  `PlatformScheduleRegistrationRequested`: the service name, a schedule name unique within that service, the
  owner, the cron expression, the command type, the operation kind, an object payload template and the enabled
  state.
- The pair of service and name identifies the schedule. A new pair creates one, and a known pair updates it and
  keeps its id.
- The first due time is strictly after the registration. Nothing is published for the past.
- A cron expression has five fields and is evaluated in UTC. In the day-of-week field 1 is Sunday, and the names
  `sun` to `sat` work too.
- `enabled` false stops the schedule. The scheduler publishes nothing more for it, an occurrence that was already
  due included.

## Rejections

A rejected command changes no schedule. It is recorded as rejected, audited as denied and not retried. Platform
rejects a registration when:

- the producer is not in `scheduling.allowed_registrars`, or differs from the service name in the payload. The
  shipped configuration allows `ratatoskr-github` and `ratatoskr-channel-digests`;
- the cron expression cannot be evaluated or never occurs;
- the command type or the operation kind breaks its grammar, or the payload is not an object;
- the owner does not exist in `identity.users` or is not active. The check runs inside the registration
  transaction, and the log class is `schedule_owner_unknown`.

The audit trail records every allowed and denied decision, and never the command payload.

## Occurrences

- The id of an occurrence is derived from the schedule id and the due time, so an occurrence is published at most
  once, also across an edit.
- When an edit arrives after a due time passed and before that occurrence was published, the old occurrence is
  still published once with its id. The new cron expression governs only the later ones.
- The command type `channel_digest.schedule.occurrence_requested.v1` is published as a contract
  `CommandEnvelope`. Its command id is the occurrence id, and its payload names the schedule, the occurrence, the
  due time and the previous grid point (`previous_due_at`), which is never more than seven days before the due
  time.
- Every other command type uses the older Platform envelope.

## Status

The view `operations.schedule_status` shows operators each schedule with its service, owner, next due time,
enabled state, and the status of the operation of its latest published occurrence.
