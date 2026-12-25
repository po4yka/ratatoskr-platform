# File capture

How a client sends a PDF file to be saved. The bytes arrive in chunks, because a phone loses its connection
and iOS suspends an app. The capture that follows is a [blob capture](content-capture.md#blob-captures).

## Sending the file

All routes are below `/v1/captures/files`. The request and answer types are those of an archive transfer.

| Step | Route | Answer |
|---|---|---|
| Open | `POST /v1/captures/files` | `201` with the token of the session |
| Send a chunk | `PUT /v1/captures/files/{token}/chunks/{index}` | `200` with a receipt |
| Ask what arrived | `GET /v1/captures/files/{token}/status` | `200` |
| Capture | `POST /v1/captures/files/{token}/finalize` | `202` with the operation |

- Only a browser session and a device session send a file. Every other session gets `403`. The bot uses
  `POST /v1/captures/blobs`.
- The opening declares the size, the SHA-256 digest, the media type and the chunk size. The size is 1 to
  `52428800` bytes; a larger file is `413`. The type is `application/pdf`; another one is `415` with
  `platform.capture.unsupported_file`.
- A session lives for 24 hours. It belongs to the user, so another user gets `404`.
- The volume must hold two times the size of the file and the reserve, by the same rule as for
  [an archive](ai-archive-acceptance.md#room-on-the-host). If not, the opening is `503` with
  `platform.capture.storage_full`.
- A deployment without `captures.file_root` answers `503` on all four routes. With it, and with a database and a
  bus, the capability `content.submit_file` is present. A client offers the feature only then.

## One key, one capture

- The opening needs an `Idempotency-Key`. The same key with the same declaration returns the live session. With
  another declaration it is `409`.
- A repeated finalize returns the same operation, also when the client sent the whole file again under the same key.
  That holds for [31 days](content-capture.md#the-key-of-a-capture). The session of a finished upload is gone after 24
  hours, so a client that comes back later opens a new one and sends the file again.
- No operation exists before the finalize succeeds, so nothing is there to cancel. A client that stops sends no
  finalize, and the chunks go when the session ends. After the finalize the capture can be
  [cancelled](operations-cancellation.md) like every other one.

## What the finalize checks

What the client says about the file is not trusted.

- A missing chunk is `400`, and the session stays open.
- When the digest of the bytes is not the declared one, the answer is `200` with the outcome `digest_mismatch`, as
  for an archive.
- `%PDF-` must stand in the first 1024 bytes. If not, the answer is `415` with `platform.capture.unsupported_file`.

After the last two the session has ended and its chunks are gone.

## The blob root

- Edge publishes the file as `<captures.file_root>/sha256/<first 2 hex digits>/<other 62 hex digits>`. The command
  names the owner `ratatoskr-platform` and the type `application/pdf`.
- The extractor reads the root through the group of the root directory. Edge gives that group to each published file
  (mode `0640`) and each directory above it (mode `0750`), whatever its umask is. Copies that are not complete lie in
  `<root>/staging`, which only Edge reads.
- The file gets its name before the command is committed, so no command names a file that is not there.
- `captures.file_root` is absolute, and neither it nor `archive_staging.root` lies in the other (rule V28).

## Removing files

The loop of the [staging reaper](ai-archive-acceptance.md#staging-and-the-reaper) also removes published files.

- Two users can send the same bytes, and they share one file. It goes when every operation that names it has been
  terminal for more than 600 seconds.
- A published file without an operation and an incomplete copy go when they are older than 3600 seconds.
- One sweep handles at most 200 files of each kind.

Tests: `crates/public-api/tests/capture_files.rs`, `crates/core/tests/config_captures.rs`.
