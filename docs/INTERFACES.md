# Platform interfaces

## Inbound

Public REST from web/mobile/extension/export-agent; anonymous cached status reads; owner-authorized
operational inspection; validated Telegram identity assertions; generic
webhooks/captures; bounded session-authenticated library search and read-state replacement; domain
operation events.

## Outbound

REST/SSE/capability/status responses; redacted operation, schedule, and audit pages; typed NATS
commands; session/device events; scheduled commands; audit records.

## Rules

- Public routes use generated OpenAPI contracts and stable error envelopes.
- `Idempotency-Key` is required for mutation/capture APIs where replay is possible.
- Commands include principal, operation, correlation, causation, idempotency, and schema version.
- Events are past-tense facts and consumers use inbox deduplication.
- `POST /v1/sessions/browser/codes`, `POST` and `DELETE /v1/sessions/browser` and
  `POST /v1/sessions/browser/refresh` are the browser sign-in
  ([specs/browser-sessions.md](specs/browser-sessions.md)). An unsafe request with the session cookie needs
  `X-Ratatoskr-Web-Request: 1` and the `Origin` of the web client.
- `POST /v1/sessions/passkey/challenges` and `POST /v1/sessions/passkey` sign in with a passkey, and
  `POST /v1/passkeys/registrations`, `POST` and `GET /v1/passkeys` and `DELETE /v1/passkeys/{passkey_id}`
  manage them ([specs/passkeys.md](specs/passkeys.md)).
- `GET` and `POST /v1/feeds`, `POST /v1/feeds/import`, `GET`, `PATCH` and `DELETE /v1/feeds/{feed_id}`,
  `GET /v1/feeds/{feed_id}/entries` and `POST /v1/feeds/{feed_id}/entries/{entry_id}/capture` are the feed
  subscriptions of a user ([specs/feeds.md](specs/feeds.md)).
- Assertions validate issuer, signature, audience, expiry, nonce, and subject binding.
- Pagination, cancellation, optimistic concurrency, upload limits, and partial success are explicit.
- Internal provider/database errors are mapped to safe public codes.
- `/v1/library/search` accepts only bounded `q`, `read_state`, `limit`, and `offset`; tenant identity
  is derived from the session, and results omit Knowledge-owned tenant and owner context.
- `/v1/library/items/{analysis_id}/read-state` replaces only read state, is idempotent, and maps a
  foreign and missing analysis to the same not-found envelope. Both library routes conform to
  workspace contract `library-search-read-state`.
- `POST` and `GET /v1/library/questions` and `GET` and `DELETE /v1/library/questions/{question_id}` are the
  questions of a user to the library ([specs/library-questions.md](specs/library-questions.md)).
- `DELETE /v1/library/items/{analysis_id}`, `DELETE /v1/library/captures/{operation_id}`, `GET /v1/library/removals`,
  `POST /v1/library/items/{analysis_id}/reanalysis` and `POST /v1/library/sources/{family}/{source_id}/return` delete an
  item, analyse it again and bring a source back ([specs/library-deletion.md](specs/library-deletion.md)).
- `/v1/status` reads cached observations only, requires no credential, sets `Cache-Control:
  no-store`, and never exposes operator-health detail or deployment topology.
- Every `/v1/admin/*` request requires a session and re-checks the live `platform.owner` grant.
  Client-side route hiding is presentation, not enforcement.
- `GET /v1/admin/model-usage` is what the models of the installation cost, for the owner
  ([specs/owner-operational-api.md](specs/owner-operational-api.md)).
- Operational pages are bounded by a maximum of 100 rows and select only the fields in the shared
  response contract; their queries never load payloads, configuration, credentials, bodies, or
  diagnostics.
