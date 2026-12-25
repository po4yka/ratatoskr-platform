# Social export acceptance

How a user uploads the official Data Export of Instagram or Threads. The user downloads it from the provider, Edge
takes it in chunks, checks it and hands it to the service of that provider. The path is the one of
[an AI archive](ai-archive-acceptance.md), and this file holds only what differs.

## Routes

All paths start with `/v1/social-exports/{provider}`, and the provider is `instagram` or `threads`. The request and
answer types are those of an AI archive.

| Route | Effect |
|---|---|
| `POST /` | Prepares the export: `202` with the operation id, the status `accepted` and the upload path. |
| `POST /{operation_id}/uploads` | Opens the transfer, or returns the one that lives: `201`. |
| `PUT /{operation_id}/uploads/{token}/chunks/{index}` | Stores one chunk of up to `16777216` bytes. |
| `GET /{operation_id}/uploads/{token}/status` | Names the stored chunks. |
| `POST /{operation_id}/uploads/{token}/finalize` | Checks the export and delivers it. |

## Who may use them

- A browser session, and the session of a phone or of the browser extension. Every other session gets `403`, also
  an export agent and the Mini App.
- An export belongs to its user and not to a device, so the user can go on with another one. An unknown provider and
  an operation of another user or of the other provider are the same `404`.
- The capabilities `social_exports.instagram` and `social_exports.threads` say that the path of that provider is
  ready: the staging root is ready, the service passed the last probe, and the consumer of the operation reports
  runs. A client offers the upload only for a provider whose capability is present. Without it the preparation is
  `503` (`edge.upstream_unavailable`), retryable.

## Size

- An export has at most `536870912` bytes, or `archive_staging.max_archive_bytes` when that is smaller. A larger one
  is `413` (`platform.social_export.too_large`), not retryable, before a byte arrives.
- The services read only the records of an export. One with media is larger and brings nothing more, so the client
  tells the user which categories to choose and to choose the format JSON.
- Every chunk counts for the request limit of the user, 120 requests a minute by default. With chunks of 8 MiB the
  largest export needs 64.

## A page that was closed

- A browser loses the file with the page, so the user chooses it again. The client makes the idempotency key from the
  provider and the digest, for example `instagram:<sha256>`. The preparation then returns the same operation, the open
  returns the same token, and the status names the chunks that need no second request.
- The key is known for 24 hours.
- An operation that has ended takes no upload any more: the open is `409`, `platform.social_export.cancelled` or
  `platform.social_export.ended`, not retryable. The client does not repeat it with the same key. To import the same
  file again it uses another key.

## Refusals

| Status | Code | Meaning |
|---|---|---|
| `409` | `platform.social_export.cancelled` | The user cancelled the import. |
| `409` | `platform.social_export.ended` | The import has ended in another way. |
| `413` | `platform.social_export.too_large` | The export is above the limit. |
| `503` | `platform.social_export.storage_full` | The host has no [room](ai-archive-acceptance.md#room-on-the-host). Retryable. |
| `503` | `platform.social_export.finalize_running` | The delivery goes on after the request. Retryable. |

## The delivery

- A verified export goes to `POST /v1/data-exports` of the listener that the gateway route of the provider names. That
  path is outside `/v1/instagram` and `/v1/threads`, so no client reaches it through Edge.
- The type is `application/zip`, and `Content-Length` is the declared size. Edge mints `x-ratatoskr-user-id`,
  `x-ratatoskr-session-kind`, `x-ratatoskr-operation-id`, `x-ratatoskr-archive-sha256`,
  `x-ratatoskr-archive-byte-size` and `x-correlation-id`. It sends no device id and no header of the caller.
- The probe is `GET /v1/capabilities` on the same listener. The service is a receiver only when the document names the
  service itself and the capability `social_export.receipt`.
- The strings and the check of the document come from the module `data_export_receipt` of
  `ratatoskr-social-contracts`. The service's side is `docs/specs/social-data-export-receipt.md` there.
- The answers of the service have the same effect as those of an
  [importer](ai-archive-acceptance.md#answers-of-the-importer). An operation that the service refused fails with
  `platform.social_export.delivery_failed`.
- At most 4 deliveries run at a time, the AI archives included.

## The operation

- The kind is `social_export.import`. Only the service of the provider reports it, on
  `evt.platform.operation.reported.v1` and with the tenant of the user
  ([operation-report-projection.md](operation-report-projection.md#who-may-report)).
- A successful end names the record of the import as its result: `result_kind` `social_export.import` and the target
  `data_export:<data_export_id>`. The client reads it at `GET /v1/{provider}/data-exports/{data_export_id}`.
- Until the delivery starts, Platform ends a [cancelled](operations-cancellation.md) import. After that nothing
  stops it.

Tests: `crates/public-api/tests/social_exports.rs`, `crates/public-api/tests/archive_receivers.rs`,
`crates/operations/tests/report_authority.rs`.
