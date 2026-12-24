# Operations cancellation

`POST /v1/operations/{operation_id}/cancel` asks for an operation to stop. Platform records the request and tells
the service that does the work. It never claims an outcome that the service did not report.

## Answers

| State of the operation | Answer |
|---|---|
| `accepted`, `queued` or `running`, and `cancellable` | `202` with the current snapshot. The status stays what the work has reached. |
| `succeeded`, `partially_succeeded`, `failed` or `cancelled` | `200` with the snapshot unchanged. Nothing is recorded or published, and this is never an error. |
| Running, and `cancellable` is `false` | `409 platform.operation.not_cancellable`. Nothing is recorded or published. |
| Missing, or owned by another user | `404`, the same answer for both. Nothing is recorded or published. |

- A call without a valid session gets the standard unauthenticated refusal.
- The route needs no `Idempotency-Key`. A repeat while the operation is still pending answers `202` again and
  queues no second command. Two calls at the same time queue exactly one.
- The operation becomes `cancelled` only when its owning service reports that status.

## What can be stopped

- `GET /v1/operations/{operation_id}`, the list and the answer of the cancel route carry `cancellable`. It is `true`
  while the operation is not finished and a service that obeys a cancel does its work.
- A `content.capture.submit` dispatched to `ratatoskr-extractor`: the extractor stops the extraction, and
  Knowledge stops the analysis.
- An `ai_archive.import` of the provider `claude`: the importer stops it until the commit of the import, and the raw
  archive stays. A cancel during the upload does not stop the upload: the importer ends the import when the archive
  arrives. When it never arrives, the reaper ends the operation as stale.
- A capture of a social provider, an import of a ChatGPT archive, a write to a vault, a site build, a digest and a
  synchronization cannot be stopped.
- `cancellable` stays `true` after a request, until the service reports the end.

## The command

- The first request queues one `cmd.platform.operation.cancel_requested.v1`, a contract `CommandEnvelope` with the
  payload `PlatformOperationCancelRequested`, which names the operation.
- The aggregate and the correlation of the envelope are `operation:<id>`, and the tenant is `user:<owner>`. The
  outbox row has the id of the command.
- Edge provisions one durable for each service that reads the command: `ratatoskr_extractor_operation_cancels`,
  `ratatoskr_knowledge_operation_cancels`, `ratatoskr_chatgpt_operation_cancels` and
  `ratatoskr_claude_operation_cancels`. Each durable gets every cancellation, so a service acknowledges and
  ignores a command for an operation that it does not run. The durable of the ChatGPT importer does not make its
  import cancellable: that is the table in `crates/operations/src/cancel.rs`.
- The recorded request, the audit record (`platform.operation.cancel_requested`) and the outbox row commit
  together. A rollback leaves none of them. The audit record keeps the correlation id of the original acceptance.
- A service that runs the operation stops on its own terms and reports the result as usual.

## Races

- A row lock covers the decision, so a cancel, a report and the stale-operation reaper never interleave. The
  first terminal status stands, later cancels answer with it, and no command is published after it.
- A report that arrives after the request keeps its own terminal status. The recorded request stays in the
  audit trail.
- The reaper ends a silent operation with `platform.operation.stale` even when a cancel is pending. It never
  marks it `cancelled`, because no service confirmed a stop.
