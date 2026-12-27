# Operations reconciliation

How an operation whose worker died reaches a terminal status. Edge runs a reaper; a client sees an ordinary
failure or partial success. The decision is in [ADR-0014](../adr/0014-stale-operation-reconciliation.md).

## What is stale

- An operation is stale when it is `accepted`, `queued` or `running`, and the newest recorded fact about it is
  older than the window. A fact is a change of status or an entry in the progress history.
- A report that advances the status writes a progress entry, and so does one with a
  [new stage or percentage](operation-report-projection.md#a-new-stage-under-the-same-status). A report that repeats
  both adds no entry, so it does not keep an operation alive. Work that stays in one stage without news for longer than
  the window is ended too.
- An operation with a live upload session is not stale, however old its last fact is. A session is live until it
  expires, unless it is `failed`. The upload of an archive takes [up to 7 days](ai-archive-acceptance.md#open-and-resume),
  and no chunk is a fact of the operation.
- A delivered archive keeps its session for one day. The importer has this day for its first report, also when the
  window is shorter. The same holds for a [captured file](file-capture.md).
- An operation whose [deletion from the library](library-deletion.md) is open is not stale. Edge repeats the deletion
  until it is done.

## What the reaper does

- It ends the operation through the same transition rule as every other writer, sets the termination time and
  adds a progress entry with a user-safe message.
- Without a recorded result the operation becomes `failed`, with one error of the code
  `platform.operation.stale`, and is marked retryable.
- With at least one recorded result it becomes `partially_succeeded`, with one warning of the same code and no
  error, and is not marked retryable. An example is a capture whose document is saved and whose analysis
  never ended.
- In the same transaction it raises a notification for the owner
  ([Operation report projection](operation-report-projection.md#telling-the-owner)).
- It selects at most 100 operations per pass, oldest first, and runs every minute. A larger backlog takes later
  passes.
- Each operation has its own transaction, which checks again under a row lock that the operation is still
  stale. A fact or an upload session that arrived in between wins.
- A second pass over the same rows changes nothing.
- A later report never moves the operation out of the status that the reaper wrote.

## The window

- `RATATOSKR__OPERATIONS__STALE_AFTER_SECONDS` sets it: default `86400`, allowed range 3600 to 2592000. A value
  outside the range stops startup, before any listener opens, with a report that names the key and the rule.
  Zero is refused too, and does not mean "disabled".
- `platform_operations_reconciled_total` counts each termination.
