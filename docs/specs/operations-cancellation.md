# Operations cancellation

`POST /v1/operations/{operation_id}/cancel` asks for an operation to stop. Platform records the request and tells
the service that does the work. It never claims an outcome that the service did not report. While Platform itself
does the work, Platform ends it.

## Answers

| State of the operation | Answer |
|---|---|
| `accepted`, `queued` or `running`, and `cancellable` | `202` with the current snapshot. The status stays what the work has reached. |
| The import of an archive or of a Data Export before its delivery starts | `200` with the operation `cancelled`. No command is published. |
| `succeeded`, `partially_succeeded`, `failed` or `cancelled` | `200` with the snapshot unchanged. Nothing is recorded or published, and this is never an error. |
| Running, and `cancellable` is `false` | `409 platform.operation.not_cancellable`. Nothing is recorded or published. |
| Missing, or owned by another user | `404`, the same answer for both. Nothing is recorded or published. |

- A call without a valid session gets the standard unauthenticated refusal.
- The route needs no `Idempotency-Key`. A repeat while the operation is still pending answers `202` again and
  queues no second command. Two calls at the same time queue exactly one.
- In every other case the operation becomes `cancelled` only when its owning service reports that status.

## What can be stopped

- `GET /v1/operations/{operation_id}`, the list and the answer of the cancel route carry `cancellable`. It is `true`
  while the operation is not finished and Platform or a service that obeys a cancel does its work.
- A `content.capture.submit` dispatched to `ratatoskr-extractor`: the extractor stops the extraction, and
  Knowledge stops the analysis.
- An `ai_archive.import` of either provider until the [delivery](ai-archive-acceptance.md#a-cancel) to its importer
  starts. Platform ends the import and removes the upload in the transaction that records the request.
- An `ai_archive.import` of the provider `claude` after that: the importer stops it until the commit of the import,
  and the raw archive stays. An import of a ChatGPT archive cannot be stopped after the delivery started, also when
  the delivery failed and can be repeated.
- A `social_export.import` until the [delivery](social-export-acceptance.md) to its service starts, in the same way.
  Afterwards nothing stops it.
- A capture of a PDF file has no operation while its bytes arrive ([file capture](file-capture.md)). A client that
  wants to stop then sends no finalize. After the finalize it is a capture as above.
- A capture of a social provider, a write to a vault, a site build, a digest and a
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
- A cancel that Platform carries out itself publishes no command. It has the same audit record.
- The recorded request, the audit record (`platform.operation.cancel_requested`) and the outbox row commit
  together. A rollback leaves none of them. The audit record keeps the correlation id of the original acceptance.
- A service that runs the operation stops on its own terms and reports the result as usual.

## Races

- A row lock covers the decision, so a cancel, a report and the stale-operation reaper never interleave. The
  first terminal status stands, later cancels answer with it, and no command is published after it.
- A cancel and the start of an archive delivery take the same row lock. When the cancel is first, no byte goes to the
  importer. When the delivery is first, the cancel gets the answer for a running import
  (tests: `crates/public-api/tests/archive_deliveries.rs`).
- A report that arrives after the request keeps its own terminal status. The recorded request stays in the
  audit trail.
- The reaper ends a silent operation with `platform.operation.stale` even when a cancel is pending. It never
  marks it `cancelled`, because no service confirmed a stop.
