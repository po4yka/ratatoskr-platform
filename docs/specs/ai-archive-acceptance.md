# AI archive acceptance

How Edge takes a ChatGPT or Claude export from a paired export agent in chunks, checks it, and hands it to the
importer of that provider. The export agent sees the routes; the importers see one receipt request. The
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

- Every request goes through the common device authentication. The caller must be an active export-agent
  device. A revoked credential gets the common authentication refusal, and stored chunks do not change.
- Preparation binds one operation of kind `ai_archive.import` to one owner, device, provider, byte size and
  SHA-256. The binding never changes.
- A valid credential of another owner, device or provider gets the same `404` as a missing transfer. The answer
  never says which part of the binding was wrong.
- Preparation answers `404` for an unknown provider, and for a provider whose path is not ready. The other
  provider stays available. A provider is ready when the staging root is ready, its receiver passed the last
  probe, and its report consumer runs.
- A receiver passes a probe only when the answer is fresh and is the receipt capability document of that
  provider. An empty document, the document of the other provider and a `404` all fail.

## Prepare

- An `Idempotency-Key` header of 1 to 255 bytes is required. A repeat with the same body returns the original
  operation. The same key with another body is a `409` conflict.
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
- A session lasts 24 hours, and one operation has at most one session.
- An identical open returns the stored token while the session is open and not expired, or `finalized`. A
  different declaration for that session is a conflict.
- A new session needs [room](#room-on-the-host). Without it the answer is the same `503`, and the operation stays,
  so a later open can succeed. One open at a time checks the room and takes it.
- A session has at most 10000 chunks, so an archive above 10485760000 bytes needs chunks larger than 1 MiB.
- A `failed` or expired session is replaced under the same operation: `201` with a new token, the old directory
  is removed, and the old token answers `404`. Recovery never creates a second operation.
- After a restart the device reads the transfer status and sends only the missing chunks.

## Chunks

- A chunk can be as large as the contract maximum, `16777216` bytes, when the transfer budget of the deployment
  allows it. A chunk whose length differs from the declared plan is refused.
- An identical repeat of an acknowledged chunk returns the recorded acknowledgement. Other bytes for the same
  index are a conflict and do not replace the chunk.

## Finalize

- Edge assembles the declared chunks in order and checks every chunk digest, the total size and the SHA-256.
- A mismatch answers with the declared and the computed digest, sets the session to `failed`, and makes no
  request to the importer.
- A verified archive goes only to the fixed receipt route of the bound provider: `POST` with
  `Content-Type: application/zip` and a `Content-Length` equal to the declared size, streamed from the verified
  file.
- Edge mints six claim headers: `x-ratatoskr-user-id`, `x-ratatoskr-device-id`, `x-ratatoskr-operation-id`,
  `x-ratatoskr-archive-sha256`, `x-ratatoskr-archive-byte-size` and `x-correlation-id`. No header of the caller
  is forwarded, so a caller can neither choose nor replace the operation id.
- After a success the session is `finalized`, its staging directory is removed, and the answer carries a
  `BlobRef` that names the importer as owner. A repeat returns the same completion.

| Answer of the importer | Result |
|---|---|
| `4xx` other than `401`, `407`, `408` and `429` | The client gets the refusal unchanged. The session and the operation are `failed`, with `platform.ai_archive.delivery_failed` at stage `delivery`. The staging directory is removed, and another finalize is `404`. |
| `401` or `407` | Edge answers `502` and the transfer stays open, because a gateway never relays these two. |
| `408`, `429`, `5xx`, unreachable or timeout | The session stays `open`, the operation stays `accepted`, and the staged bytes stay. A later finalize can succeed. |

The stored error of a refused delivery is generic and holds nothing from the importer's answer.

## Room on the host

Edge keeps the chunks of an archive and its assembled copy until the importer has the bytes. The free space of the
staging volume must hold, in bytes:

- two times the declared size of the archive;
- for each other live transfer, two times its declared size without the chunks that are stored already;
- a reserve of `1073741824`, because the database, the bus and the other services write to the same volume.

A volume that cannot be measured has no room. The host therefore needs about 21 GiB free for one archive of 10 GiB, and
about 31 GiB when the importer keeps its copy on the same volume, plus what the importer extracts. A smaller disk still
takes smaller archives.

Tests: `crates/public-api/tests/archive_staging_room.rs`.

## Staging and the reaper

- `archive_staging.root` is an absolute, private directory. Edge writes nothing outside it.
- Edge runs the reaper only when an archive receiver is configured, every
  `archive_staging.sweep_interval_seconds`: default 300, allowed range 30 to 3600 (rule V23).
- One sweep handles at most 200 sessions and 200 orphans, oldest first.
- It reaps a transfer that is expired, `failed`, `finalized` with a leftover directory, or owned by an operation
  that has been terminal for more than 600 seconds. It removes the token directory first and the row second, so a
  failed removal leaves the row for the next sweep. Each reason is counted on its own.
- It removes a directory named `rst_*` without a row, and a `.readiness-*` file, when older than 3600 seconds.
- It never follows a symbolic link, never leaves the root, and never touches an unexpired `open` transfer of an
  operation that is not terminal.
- Every sweep checks readiness again. Staging is ready only while the root is writable and the volume has the
  reserve free. The size of one archive does not decide the readiness.
