# Content capture

How Platform accepts a request to capture content and hands it on as a typed command. The command itself is
`docs/specs/content-capture-command.md` of `ratatoskr-workspace`.

## URL captures

- `POST /v1/captures` and the webhook adapter both store a complete `CommandEnvelope` in the outbox. Its payload
  is `ContentCaptureRequested` in the URL form.
- The producer is `ratatoskr-platform`, the aggregate is `operation:<operation id>`, and the tenant is
  `user:<principal>`. For a webhook the principal is the owner of the source.
- The idempotency key in the command is the SHA-256 of the caller's idempotency string.

## Social captures

- A URL capture can name a social provider. Then the command goes to that provider's lane instead of the
  extractor.
- The URL must be an `https` permalink on a host of that provider. For `threads` these are `threads.net`,
  `www.threads.net`, `threads.com` and `www.threads.com`. `http` and any other host, such as
  `threads.com.evil.example`, are `400`.

## Blob captures

- `POST /v1/captures/blobs` captures a blob that Telegram already stored. Only a Telegram Mini App session may
  call it. A browser, device or API token session gets `403` (`platform.auth.forbidden`).
- The blob is a SHA-256 `BlobRef` owned by `ratatoskr-telegram`. Another owner, such as `ratatoskr-vault`, is
  `403`. The length must be 1 to `52428800` bytes.
- An `Idempotency-Key` is required, and the answer is `202` with the operation id. A refusal stores no operation
  and no outbox row.
- One accepted request emits exactly one `cmd.content.capture.requested.v1` in the blob form. A retry with the
  same key and blob returns the same operation id and emits nothing. The same key with another blob is `409`.
