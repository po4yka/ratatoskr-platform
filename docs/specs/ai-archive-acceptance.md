# AI archive acceptance

How Edge takes a ChatGPT or Claude export in chunks, checks it, and hands it to the importer of that provider. A
paired export agent or the browser of the user sends it; the importers see one receipt request. The
cross-repository contract is `docs/specs/ai-archive-upload-path.md` of `ratatoskr-workspace`.

## Routes

All paths start with `/v1/ai-archives/{provider}`, and the provider is `chatgpt` or `claude`.

| Route | Effect |
|---|---|
| `POST /` | Prepares the archive: `202` with the operation id, the status `accepted` and the upload path. |
| `POST /{operation_id}/uploads` | Opens the transfer: `201` with the token, the chunk size and the expiry. |
| `PUT /{operation_id}/uploads/{token}/chunks/{index}` | Stores one chunk. |
| `GET /{operation_id}/uploads/{token}/status` | Names the acknowledged chunks and counts the missing ones. |
| `POST /{operation_id}/uploads/{token}/finalize` | Checks the archive and delivers it. |

## Who may use them

- An active export-agent device, and a browser session of the user. The person who has the export file of the provider
  can then upload it without the agent. The session of a phone, the browser extension or the Obsidian plugin, the
  Mini App and an API token get the `404` of an unknown provider. A deploy command and a session of a site owner do
  not reach the routes: the common authentication refuses them with `403` and `401`.
- A browser session authenticates with its cookie, and an unsafe request needs the origin and the header of
  [browser-sessions.md](browser-sessions.md#forged-requests).
- A revoked credential gets the common authentication refusal, and stored chunks do not change.
- Preparation binds one operation of kind `ai_archive.import` to one owner, provider, byte size and SHA-256, and the
  one of an export agent also to its device. The binding never changes.
- An archive from a browser belongs to the user and to no device, so any browser session of the user can go on with
  it. An export agent does not see it, and a browser does not see the transfer of an agent. Both see the operation
  at `GET /v1/operations/{operation_id}`, and both can [cancel](#a-cancel) it.
- A valid credential of another owner, device or provider gets the same `404` as a missing transfer. The answer
  never says which part of the binding was wrong.
- The capabilities `ai_archives.chatgpt` and `ai_archives.claude` say that the path of that provider is ready and
  that the caller may upload. A client offers the upload only for a provider whose capability is present.
- Preparation answers `404` for an unknown provider, and for a provider whose path is not ready. The other
  provider stays available. A provider is ready when the staging root is ready, its receiver passed the last
  probe, and its report consumer runs.
- A receiver passes a probe only when the answer is fresh and is the receipt capability document of that
  provider. An empty document, the document of the other provider and a `404` all fail.

## Prepare

- An `Idempotency-Key` header of 1 to 255 bytes is required. A repeat with the same body returns the original
  operation. The same key with another body, or for the other provider, is a `409` conflict.
- A browser and an export agent of one user cannot share a key: the second one gets the same `409`. The agent makes
  its key as `ratatoskr-export-agent/sha256/<sha256>`, and a browser makes it from the provider and the digest, for
  example `chatgpt:<sha256>`.
- The key is known for 24 hours. A repeat after that is a new operation with its own upload. The first operation, when
  nobody continued it, ends as `failed` through the
  [reaper of stale operations](operations-reconciliation.md).
- The declared size must be above zero, and the digest is 64 lowercase hex characters.
- `archive_staging.max_archive_bytes` bounds the declared size: default `10737418240`, allowed range `1048576`
  to `10737418240`. A larger declaration is `413` (`platform.request.payload_too_large`). This ceiling does not
  depend on the body budget of one request, so an archive above that budget and below the ceiling is accepted.
- An archive that has no [room](#room-on-the-host) is `503` (`platform.ai_archive.storage_full`), retryable, and
  creates nothing. A repeat of an accepted preparation gets its answer without this check.
- The reservation of the key, the operation, the binding and the audit record commit together.

## Open and resume

- The declaration must repeat the prepared size and digest, with the media type `application/zip`. Another media
  type is `400` (`platform.request.invalid`), and no transfer exists afterwards.
- One operation has at most one session. It lasts 24 hours from the open, and each newly stored chunk gives it 24
  hours again, up to 7 days after the open. An archive of 10 GiB then needs about 142 kbit/s without a pause. A
  session without a new chunk for 24 hours ends, because it holds the disk of the host.
- While the session lives, the import stays open. When the session has expired and nobody reported for the
  [window](operations-reconciliation.md#the-window), the import ends as `failed` with `platform.operation.stale`.
- An identical open returns the stored token while the session is open and not expired, or `finalized`. A
  different declaration for that session is a conflict.
- A new session needs [room](#room-on-the-host). Without it the answer is the same `503`, and the operation stays,
  so a later open can succeed. One open at a time checks the room and takes it.
- A session has at most 10000 chunks, so an archive above 10485760000 bytes needs chunks larger than 1 MiB.
- A `failed` or expired session is replaced under the same operation: `201` with a new token, the old directory
  is removed, and the old token answers `404`. Recovery never creates a second operation.
- An operation that has ended opens no new session. A `cancelled` one is `409` (`platform.ai_archive.cancelled`). A
  `succeeded`, `partially_succeeded` or `failed` one is `409` (`platform.ai_archive.ended`). Both are not retryable,
  and the dead session is removed. The archive then needs a preparation with a new key, or with the old key after
  its 24 hours. An open that finds a live or `finalized` session still returns its token.
- After a restart the device reads the transfer status and sends only the missing chunks. A browser loses the file with
  the page, so the user chooses it again, and the same key leads to the same session.

## Chunks

- A chunk can be as large as the contract maximum, `16777216` bytes, when the transfer budget of the deployment
  allows it. A chunk whose length differs from the declared plan is refused.
- An identical repeat of an acknowledged chunk returns the recorded acknowledgement. Other bytes for the same
  index are a conflict and do not replace the chunk.
- Every request counts for the request limit of the user, `public.actor_requests_per_minute`: 120 by default, all at
  once or two in a second. All sessions of the user share it. A chunk above it is `429`
  (`platform.limit.rate_exceeded`) with `Retry-After`, stores nothing and changes nothing. The client waits and sends
  the same chunk again.
- An archive of 10 GiB is 1280 chunks of 8 MiB, which this limit lets through in 580 seconds at the fastest. It
  slows only an uplink of more than 134 Mbit/s. Chunks of 16 MiB halve the number of requests.

## Finalize

- Edge reads the stored chunks twice and writes no second copy. The first pass checks every chunk digest, the total
  size and the SHA-256 of the whole archive. The second pass sends the same files to the importer.
- A mismatch answers with the declared and the computed digest, sets the session to `failed`, and makes no
  request to the importer.
- A verified archive goes only to the fixed receipt route of the bound provider: `POST` with
  `Content-Type: application/zip` and a `Content-Length` equal to the declared size.
- When a chunk no longer has its recorded size in the second pass, Edge breaks the request off before that chunk, so
  the importer never sees a complete body. A change that keeps the size is found by the importer, which checks the
  SHA-256 claim.
- Edge mints the claims `x-ratatoskr-user-id`, `x-ratatoskr-session-kind`, `x-ratatoskr-operation-id`,
  `x-ratatoskr-archive-sha256`, `x-ratatoskr-archive-byte-size` and `x-correlation-id`. The archive of an export agent
  also has `x-ratatoskr-device-id`, and the one of a browser has no such header. No header of the caller
  is forwarded, so a caller can neither choose nor replace the operation id.
- After a success the session is `finalized`, its staging directory is removed, and the answer carries a
  `BlobRef` that names the importer as owner. A repeat returns the same completion for 24 hours, also after the
  import has ended.

### The delivery and the request

- The check and the delivery run in one task for each session. The task does not end when the device disconnects, and
  another finalize of the same session joins it. The importer gets the archive once.
- A request waits at most 30 seconds, and at most four fifths of `public.request_timeout_seconds`. The export agent
  gives a request up after 60 seconds without data. Then the answer is `503`
  (`platform.ai_archive.finalize_running`), retryable, and the task goes on.
- At most 4 deliveries run at a time, those of [Data Exports](social-export-acceptance.md) included, because each one reads its
  whole archive twice from the one disk. One more
  finalize is `503` (`platform.limit.overloaded`), retryable.
- The check has a time limit, and the delivery has the same one again: 300 seconds and one second for each 10 MiB of
  the declared size. That is 1324 seconds for 10 GiB. The importer writes and hashes the archive on the same disk
  while Edge reads it, and a solid-state disk that is slower than 10 MiB/s is broken or full of other work.
- A delivery gives its session time for both limits and two hours more, up to 8 days after the open.
- A stop of Edge ends the tasks within 5 seconds. The sessions stay `open`, and the next finalize starts again from
  the first chunk. The same is true after a crash.
- Edge remembers the last 64 mismatches and final refusals in memory, so a device that was away gets the answer. After
  a restart of Edge that answer is gone, and finalize is `404`.

Tests: `crates/public-api/tests/archive_deliveries.rs`.

### A cancel

- Until the delivery starts, a [cancel](operations-cancellation.md) of the operation ends the import, for both
  providers. The delivery starts when the check has passed. The cancel removes the session and its chunks.
- From then on an open, a chunk, a status read and a finalize of its device are `409`
  (`platform.ai_archive.cancelled`), not retryable. Preparation with the same key returns the cancelled operation.
- After the start of the delivery the importer decides, also when that delivery failed and the device repeats it.

### Answers of the importer

| Answer of the importer | Result |
|---|---|
| `4xx` other than `401`, `407`, `408` and `429` | The client gets the refusal unchanged. The session and the operation are `failed`, with `platform.ai_archive.delivery_failed` at stage `delivery`. The staging directory is removed, and another finalize gets the same refusal. |
| `401` or `407` | Edge answers `502` and the transfer stays open, because a gateway never relays these two. |
| `408`, `429`, `5xx`, unreachable or timeout | The session stays `open`, the operation stays `accepted`, and the staged bytes stay. A later finalize can succeed. |

A refusal that the importer gives before it reads the archive arrives too
([how](edge-gateway.md#an-answer-before-the-whole-request)).

The stored error of a refused delivery is generic and holds nothing from the importer's answer.

## Room on the host

Edge keeps the chunks of an archive until the importer has stored its own copy, and on the host both lie on the same
volume. An archive that Edge can stage and the importer cannot store would fail after hours of upload, so Edge asks
for both at the start. The free space of the staging volume must hold, in bytes:

- two times the declared size of the archive;
- for each other live transfer, two times its declared size without the chunks that are stored already.
  A [file to capture](file-capture.md) and a [Data Export](social-export-acceptance.md) are such transfers too;
- a reserve of `1073741824`, because the database, the bus and the other services write to the same volume.

A volume that cannot be measured has no room. The host therefore needs about 21 GiB free for one archive of 10 GiB, plus
what the importer extracts. A smaller disk still takes smaller archives.

Tests: `crates/public-api/tests/archive_staging_room.rs`.

## Staging and the reaper

- `archive_staging.root` is an absolute, private directory. Edge writes nothing outside it.
- Edge runs the reaper only when an archive receiver, a route to Instagram or Threads, or a
  [root for captured files](file-capture.md) is configured, every `archive_staging.sweep_interval_seconds`: default 300, allowed range 30 to 3600 (rule V23).
- One sweep handles at most 200 sessions and 200 orphans, oldest first.
- It reaps a transfer that is expired, `failed`, or `open` for an operation that has been terminal for more than 600
  seconds, and never one whose delivery runs. A `finalized` one keeps its row until it expires. It removes the token directory first and the row second, so a
  failed removal leaves the row for the next sweep. Each reason is counted on its own.
- It removes a directory named `rst_*` without a row or with a `finalized` one, and a `.readiness-*` file, when older than 3600 seconds.
- It never follows a symbolic link, never leaves the root, and never touches an unexpired `open` transfer of an
  operation that is not terminal.
- Every sweep checks readiness again. Staging is ready only while the root is writable and the volume has the
  reserve free. The size of one archive does not decide the readiness.
