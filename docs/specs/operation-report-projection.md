# Operation report projection

How Edge turns a domain service's operation report into the snapshot that a client reads. Platform stores the
references and diagnostics of a report, never the content behind them. The producer rules of the fleet are
`docs/specs/operation-report-authority.md` of `ratatoskr-workspace`.

## What a report leaves behind

- Edge stores the complete result references of a valid `platform.operation.reported.v1` report and returns them
  unchanged. A `BlobRef` keeps its target, owner, digest, media type and byte length.
- Errors and warnings round-trip complete too. An error keeps its retryability, and a warning keeps its field
  path and any additive data.
- An `ai_archive.import` result keeps its `ai_archive_import_summary` unchanged. Edge does not interpret archive
  content or diagnostics.
- A result target can be any valid `EntityRef`, with an underscore in its kind too (`ai_archive:<uuid>`).
- The status, results, errors, warnings and the inbox record of one report commit together or not at all.

## What Edge rejects

A rejected report is recorded in the inbox as rejected. It changes nothing in the operation, and the snapshot
stays readable.

- A report that does not parse, or that contradicts itself: for example `partially_succeeded` with neither a
  warning nor an error, or `failed` without an error.
- A report for an operation that Platform does not have.
- A report that fails one of the authority checks below.
- A second, different terminal status. This is also logged as an error.

An older status after a newer one is stale, and the same status with the same stage and progress is a duplicate. Both
are normal traffic, leave the snapshot unchanged and write no progress entry.

## A new stage under the same status

- A report with the status that an `accepted`, `queued` or `running` operation has already, but with another stage or
  percentage, changes these two and adds one progress entry. The status and `status_changed_at` stay. The event
  stream then sends the entry, and no notification is raised.
- A stage or a percentage that the report leaves out keeps its value.
- Only a newer report does this. `occurred_at` of the envelope decides, not the arrival: a report that is as old as
  the newest one taken or older is stale, also when it arrives for the first time. A report without a valid
  `occurred_at` can advance the status, but it never changes the stage alone.
- A newer report that repeats the stage and the percentage writes no entry. It counts as the newest one, so a report
  from before it changes nothing afterwards.
- After a terminal status no stage changes.

Tests: `crates/operations/tests/stages.rs`.

## A capture with an analysis

- The extractor reports `running` with the stage `analysis` and the document result (`content.document`).
  A social service may do the same with the preserved post (`social.post`). Knowledge then reports the terminal
  status, with the analysis result when it has one. The first result stays, so the last snapshot holds both.
- The service of the capture may also end the operation itself, for example when it has no text of the post or the
  post did not change. The first terminal report stands.
- The two reports can arrive in either order. When the end comes first, the later `running` report is stale: the
  status stays, and its result is still added. The order of `results` therefore means nothing, and a
  client selects by `result_kind`.
- A client can cancel a capture of the extractor until the terminal report, so also during the analysis. A capture of a
  social provider cannot be cancelled: [operations-cancellation.md](operations-cancellation.md).

## Who may report

Every check runs before the report is applied. Edge compares the envelope `tenant_id`, the envelope `producer`
and the ingress subject with the stored operation.

| Operation kind | Allowed producers |
|---|---|
| `content.capture.submit` | `ratatoskr-extractor`, `ratatoskr-x`, `ratatoskr-instagram`, `ratatoskr-threads` |
| `channel_digest.subscription.set`, `channel_digest.run`, `channel_digest.schedule.occurrence` | `ratatoskr-channel-digests` |
| `notes.connection.connect`, `notes.file.write`, `notes.connection.write_mode` | `ratatoskr-notes` |
| `sites.release.build` | `ratatoskr-sites` |
| `github.sync` | `ratatoskr-github` |
| `library.item.reanalyze` | `ratatoskr-knowledge` |
| `ai_archive.import` | the producer of the bound provider |
| `social_export.import` | `ratatoskr-instagram`, `ratatoskr-threads` |

- This is one table in `platform_operations`. A kind that is not in it allows no producer.
- `tenant_id` must be present and equal `user:<owner>` of the operation.
- For every kind but `ai_archive.import`, the producer must also equal the `reporter` that the operation
  recorded. An operation without a reporter accepts no report.
- One second producer is allowed: `ratatoskr-knowledge`, for a `content.capture.submit`, whichever service it was
  dispatched to. It is the recorded reporter only of a `library.item.reanalyze`.

### The recorded reporter

`operations.operations.reporter` names the service that the work was dispatched to. `accept` refuses a reporter
that the kind does not list, and then records no operation.

| Intake | Reporter |
|---|---|
| URL capture, blob capture, webhook content capture | `ratatoskr-extractor` |
| Social capture, from the browser extension or a [sent link](content-capture.md#from-a-sent-link) | `ratatoskr-x`, `ratatoskr-instagram` or `ratatoskr-threads`, by provider |
| Channel-digest routes | `ratatoskr-channel-digests` |
| Notes connect, write and write-mode routes | `ratatoskr-notes` |
| Site build | `ratatoskr-sites` |
| [New analysis of an item](library-deletion.md#a-new-analysis) | `ratatoskr-knowledge` |
| Scheduled occurrence | the `service_name` of the schedule, or none when the table does not list it for the kind |
| AI archive | `ratatoskr-chatgpt` or `ratatoskr-claude`, by provider |

### AI archive reports

- They arrive on `evt.ai-archive.chatgpt.operation.reported.v1` and
  `evt.ai-archive.claude.operation.reported.v1`, in the unchanged `platform.operation.reported.v1` envelope.
- The subject, the producer (`ratatoskr-chatgpt` or `ratatoskr-claude`) and the provider bound to the operation
  must name the same provider. A report for any other kind of operation is rejected on these subjects.
- An envelope without `tenant_id` is accepted when Platform's acceptance record of that operation names its
  owner. Without such a record, or with a record of another owner, the tenant is required. A `tenant_id` that is
  present is always checked.
- On the bus, each provider has its own credential. It publishes only its own archive report subject, cannot
  publish the other provider's, and cannot subscribe to the global event wildcard. Anonymous publication is
  refused. Credentials stay outside repository files and diagnostics.
- The admin readiness projection shows the staging root, the receipt path and the report consumer of each
  provider. This adds no public capability name. When one of them is down, preparation is refused for the
  affected provider; the staging root is common to both.

## Telling the owner

- When a report ends an operation as `failed`, and when the reaper ends a silent one, Platform raises
  `platform.notification.raised.v1` of the class `operation_failed`. The recipient is the owner, and
  `operation_ref` names the operation.
- The title names the work, for example `The capture of a link failed`, or `The capture of a link did not finish`
  when the operation keeps a result. The message is the user-safe message of the error or the warning.
- The outbox row commits with the end of the operation, so one failure raises one notification. A repeated or
  stale report raises none.
- `succeeded`, `cancelled` and a reported `partially_succeeded` raise none. Neither does a failure that Edge finds
  while it answers the request, such as an archive or a vault write that the service refuses: the caller has the
  answer. The service that does the work raises no `operation_failed` for an operation of Platform.
- A capture or a [new analysis](library-deletion.md#a-new-analysis) that a session of the Telegram bot asked for raises
  none, because the bot shows its end in the message of that request. `operations.operations.followed_by_bot` records this when the operation is accepted. The bot's
  session is the kind `telegram_mini_app`. A Mini App with the same kind of session would need its own mark.
- The capture of an entry of a feed raises none, because the list of the entries shows its end
  ([feeds.md](feeds.md)). `operations.operations.from_feed` records this when the operation is accepted.
- Work that no schedule started raises one for each failure, also when a schedule starts work of the same kind.
- Work that a schedule started raises one for the first failure, and none until an operation of the same schedule
  succeeds or reports `partially_succeeded`. `cancelled` changes nothing. An operation that the reaper ends is a
  failure here, also when it keeps a result.
- The same schedule is the same row of `operations.schedules`, the pair of service and name in
  [schedule-registration.md](schedule-registration.md). Two schedules of one service, such as an hourly and a daily
  synchronization, each raise their own. A new registration of the pair, a new cron expression or a stop and a start
  begins nothing new.
- The state is `operations.schedules.failure_raised_at`. It commits with the end of the operation, so neither a
  restart nor two failures at the same moment raise a second one. The order is the order in which the ends are applied.
- A failure with a code of this list raises none, whoever started the work, and is not the first failure of a
  schedule. The service that reports it raises its own notification, which says what to do.
  - `github.sync.reauthorization_required`
- Whether and where the text is shown is up to `ratatoskr-telegram`: `docs/specs/telegram-notification-integration.md`
  of `ratatoskr-workspace`.

Tests: `crates/operations/tests/failure_notification.rs`, `crates/public-api/tests/capture.rs`.

## Concurrent writers

One function applies every transition. It locks the operation row before it reads the status. When two writers
fail one operation at the same time, the second one waits, gets `Duplicate`, and the operation holds one
`failed` progress entry.

An Edge failure path adds its error only when its own write advanced the status. The projection of a report does
not have that check: an accepted report that is stale or a duplicate still adds its results, errors and warnings,
and its error replaces the retryable flag.

Tests: `crates/operations/tests/report_authority.rs`, `crates/operations/tests/analysis_reports.rs`, `crates/operations/tests/lifecycle.rs`.
