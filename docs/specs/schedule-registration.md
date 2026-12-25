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
- A registration that enables a disabled schedule again sets the next due time strictly after that registration. The
  times that passed while the schedule was disabled are never published.

## Command types

The scheduler publishes only commands that it has a contract for. The table `operations.schedules` refuses any other
type too, also for a row that an operator writes by hand.

| Command type | Payload template | Payload of an occurrence | Aggregate |
|---|---|---|---|
| `channel_digest.schedule.occurrence_requested.v1` | any object, not read | the schedule, the occurrence, the due time and the previous grid point (`previous_due_at`), which is never more than seven days before the due time | `schedule-occurrence:<id>` |
| `github.sync.requested.v1` | `{"mode": "incremental"}` or `{"mode": "full"}`, and no other field | the template | `operation:<id>` |

- The operation kind of a GitHub schedule is `github.sync`. Only `ratatoskr-github` may report for it.
- A row whose payload is not the payload of its type publishes nothing: the scheduler counts a failure and tries again
  at the next pass.

## Rejections

A rejected command changes no schedule. It is recorded as rejected, audited as denied and not retried. Platform
rejects a registration when:

- the producer is not in `scheduling.allowed_registrars`, or differs from the service name in the payload. The
  shipped configuration allows `ratatoskr-github` and `ratatoskr-channel-digests`, and only the NATS identities of
  these two may publish the command;
- the cron expression cannot be evaluated or never occurs;
- the operation kind breaks its grammar;
- the command type is not in the table above, or the payload is not the payload of that type;
- the owner does not exist in `identity.users` or is not active. The check runs inside the registration
  transaction, and the log class is `schedule_owner_unknown`.

The audit trail records every allowed and denied decision, and never the command payload.

## Occurrences

- The id of an occurrence is derived from the schedule id and the due time, so an occurrence is published at most
  once, also across an edit.
- The scheduler can be late, for example after a time without power. A digest covers the window before its due time,
  so each due time that passed is published, one with each pass. A GitHub synchronization reads the current state, so
  one occurrence stands for all the times that passed: it has the first of them as its due time, and the next due time
  is after now.
- When an edit of an enabled schedule arrives after a due time passed and before that occurrence was published, the old
  occurrence is still published once with its id. The new cron expression governs only the later ones.
- Every occurrence is published as a contract `CommandEnvelope`. Its command id is the occurrence id, its
  correlation is `operation:<id>` of the operation that the occurrence created, and its tenant is `user:<owner>`.

## Status

The view `operations.schedule_status` shows operators each schedule with its service, owner, next due time,
enabled state, and the status of the operation of its latest published occurrence.
