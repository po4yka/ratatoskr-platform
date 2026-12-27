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

A capture of a post goes to the service of its provider and not to the extractor. The command is
`docs/specs/social-browser-capture-command.md` of `ratatoskr-contracts`.

### From the browser extension

- `POST /v1/captures` with a `social` member names the provider, the time of the capture and the acquisition
  `browser_extension`. Any other acquisition is `400`, also `sent_link`, which only Platform sets.
- The URL must be an `https` permalink on a host of that provider. For `threads` these are `threads.net`,
  `www.threads.net`, `threads.com` and `www.threads.com`. `http` and any other host, such as
  `threads.com.evil.example`, are `400`.
- `social.text` is the plain text of the post as the browser of the user showed it. It is optional. It
  has at most 65536 bytes of UTF-8 and no control character except tab, line feed and carriage return. A text that breaks this is `400` (`platform.request.invalid`), not retryable,
  and no operation exists afterwards.
- A text that is `null`, empty or white space only counts as absent, and the command has no `text` member then.
- Platform puts the text into the command unchanged and nowhere else: not into the operation, the audit record, a log,
  a metric or an error. The outbox row holds the whole command, so the text stays there for
  `RATATOSKR__RETENTION__OUTBOX_DAYS` after the publication: 30 days by default. A row that waits goes when its
  operation ends, and one that the broker refused for good stays until an operator resolves it. The command stream
  of the broker keeps a message for 7 days.
- The longest text takes at most 393216 bytes in the JSON of the request and 131072 in the command. The default body
  limit is 1 MiB, and an outbox row holds up to 786432 bytes. The ledger compares a repeated body by its hash.

### From a sent link

- `POST /v1/captures` without a `social` member, from the bot, the web client or a phone, is a sent link. When it
  leads to a post, the command goes to the service of that provider with the acquisition `sent_link`. `captured_at`
  is the moment when Platform accepted it.
- `RATATOSKR__CAPTURES__SENT_LINK_SERVICES` names the services that get such links: `x`, `instagram`, `threads`. The
  default is none. The extractor gets the links of every service that is not named. A named service without its
  gateway route stops the start of Edge.
- The two choices give different results:
  - **Named:** the post is saved in the library of its provider, with the result `social.post`. Instagram and
    Threads save such a link without a text and without a request to Meta. X reads the post through its paid API, within
    its own daily limit. Without a key, without room in the day or without credits it saves the link without a text too.
    Nothing analyses a post without a text until the browser extension sends the same post with its text.
  - **Not named:** the extractor saves what the public page shows as a document, and Knowledge analyses it. When the
    page shows no text without a sign-in, the capture fails.
- These links lead to a post. The rules are not wider than the grammar of the service that gets the link.

| Service | Hosts | Path |
|---|---|---|
| X | `x.com`, `twitter.com`, also with `www.` or `mobile.` | `status` or `statuses`, then an id of 1 to 19 digits; anything may follow |
| Instagram | `instagram.com`, also with `www.` or `m.`; `instagr.am`, also with `www.` | `/p/`, `/reel/`, `/reels/` or `/tv/` and a code of 1 to 64 characters, also after a user name |
| Threads | `threads.net`, `threads.com`, also with `www.` | `/@<handle>/post/<code>` or `/t/<code>`: a handle of 1 to 30 characters, a code of 1 to 128 |

- Every other link goes to the extractor: a profile, a search, a link of a shortener such as `t.co`, and a link with
  credentials, a port or a character outside ASCII. Platform does not follow a link to find out where it leads.
- The command carries the link as the user sent it. Only `http` becomes `https`, because the command takes no other
  scheme.
- A webhook capture always goes to the extractor. A program sent it, and the social command states an explicit act
  of the user.

Tests: `crates/public-api/src/sent_links.rs`, `crates/public-api/tests/capture.rs`,
`crates/public-api/tests/capture_text.rs`,
`crates/core/tests/config_captures.rs`.

## The key of a capture

- The `Idempotency-Key` of `POST /v1/captures`, `POST /v1/captures/blobs` and
  [`POST /v1/captures/files`](file-capture.md#one-key-one-capture) is known for 31 days after the capture was accepted.
  A phone keeps a capture for up to 30 days while the server is away. A repeat with the same body returns the
  original operation and sends no command, also when that operation has ended. On `/v1/captures` the
  same body means the same bytes.
- When the operation does not exist any more, or its item was [deleted from the library](library-deletion.md), its key is
  gone too, and a repeat is a new capture.
- The event identifier of a webhook, which names a capture too, is known for 31 days. The key of any other command
  is known for 24 hours.
- After that time the operation gives its key back, and a repeat is a new operation with a new command. Two such
  repeats at the same time make one operation.
- One user has one key for all capture routes. The same key on a second of them is `409`
  `platform.request.idempotency_conflict`, also with the same body.

Tests: `crates/public-api/tests/capture_key_lifetime.rs`, `crates/public-api/tests/capture_files.rs`,
`crates/public-api/tests/released_keys.rs`, `crates/ingest/tests/webhook.rs`.

## Blob captures

A client that has the file itself sends it through [`/v1/captures/files`](file-capture.md).

- `POST /v1/captures/blobs` captures a blob that Telegram already stored. Only a Telegram Mini App session may
  call it. A browser, device or API token session gets `403` (`platform.auth.forbidden`).
- The blob is a SHA-256 `BlobRef` owned by `ratatoskr-telegram`. Another owner, such as `ratatoskr-vault`, is
  `403`. The length must be 1 to `52428800` bytes.
- An `Idempotency-Key` is required, and the answer is `202` with the operation id. A refusal stores no operation
  and no outbox row.
- One accepted request emits exactly one `cmd.content.capture.requested.v1` in the blob form. A retry with the
  same key and blob returns the same operation id and emits nothing. The same key with another blob is `409`.
