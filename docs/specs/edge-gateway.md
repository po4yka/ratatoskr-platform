# Edge gateway

How Edge gives public clients access to the HTTP APIs of the domain services on the one host. Clients, and every
service behind a route, see this. The decision is in [ADR-0015](../adr/0015-edge-routing-model.md).

## Routes

| Prefix | Service | Loopback port |
|---|---|---|
| `/v1/k` | Knowledge | 8091 |
| `/v1/gh` | GitHub | 8092 |
| `/v1/vault` | Vault | 8093 |
| `/v1/x` | X | 8094 |
| `/v1/instagram` | Instagram | 8095 |
| `/v1/chatgpt` | ChatGPT Archive | 8096 |
| `/v1/claude` | Claude Archive | 8097 |
| `/v1/notes` | Notes | 8099 |
| `/v1/sites` | Sites | 8100 |
| `/v1/threads` | Threads | 8101 |

- Edge authenticates the principal first. A request without a valid credential gets a contract error envelope,
  and the service is not called. Only the public class of `/v1/sites` is anonymous
  ([ADR-0017](../adr/0017-public-route-class.md)).
- The generic proxy covers every prefix except `/v1/sites`, which has its own route classes:
  `docs/specs/site-route-classes.md` of `ratatoskr-workspace`.
- A site belongs to one user. The sites service knows the owner and answers `404` to every other user, also to one
  who holds the owner grant. Edge checks it itself only for `DELETE .../manifest/approval` and
  `POST .../sign-in-codes`, which it answers without that service: they need the user who approved the site
  (tests: `crates/public-api/tests/site_ownership.rs`).
- Archive receipts go to `127.0.0.1:8096` (ChatGPT) and `127.0.0.1:8097` (Claude) at the fixed path
  `/v1/ai-archives/receipt`. The configuration is refused when only one of the two routes exists, when a provider
  points at the service of the other, or when two routes share a port. When one receiver or its report path is
  unavailable, only that provider is refused. [AI archive acceptance](ai-archive-acceptance.md) holds the rest,
  with the rules for a receiver that refuses a finalize.
- The Data Exports of Instagram and Threads go to `/v1/data-exports` on the listeners of their gateway routes
  ([social export acceptance](social-export-acceptance.md)).
- The two listeners of ChatGPT and Claude serve the reads under `/v1/chatgpt` and `/v1/claude`. No public path reaches the receipt
  path on them: it is outside both prefixes, and a path that would leave its prefix is `404`
  (tests: `crates/public-api/tests/gateway_archive_services.rs`).
- X serves no listener yet. Edge answers `503` on its routes and shows its capabilities as stale.
- Vault serves its reads and no capability document. Its section in `/v1/capabilities` therefore has
  `document: null` and stays stale, and Edge relays its routes all the same. The section alone tells a client that the
  deployment routes Vault (tests: `crates/public-api/tests/vault_routes.rs`).
- The public document `openapi/openapi.json` describes the reads that clients use of `/v1/gh`, `/v1/claude`,
  `/v1/threads`, `/v1/instagram` and `/v1/vault`, and the preview of a GitHub repository with the action on it. Edge has no
  handler for them and does not check the answers. The service owns the rules: `docs/specs/catalog-read-api.md` and
  `docs/specs/repository-interaction-api.md` of `ratatoskr-github`, and `docs/specs/read-routes.md` of each of the other
  four repositories. A test compares each description with an example that the service produced
  (`tools/openapic/tests/service_examples.rs`).
- A configuration with a route that is not in the table, or with another prefix or port, is refused.
- A configuration violation names its route in `key` and `env_var`, one entry for each failed field: a wrong
  ChatGPT port gives `gateway.routes.chatgpt.listener` and
  `RATATOSKR__GATEWAY__ROUTES__CHATGPT__LISTENER`.

## Identity claims

- Edge removes every inbound `x-ratatoskr-*` header, the `Authorization` header and the cookies.
- Edge removes `Set-Cookie` and every `x-ratatoskr-*` header from the answer of a service.
- It forwards only claims that it mints: `x-ratatoskr-user-id`, `x-ratatoskr-session-kind`, `x-correlation-id`,
  and for a device `x-ratatoskr-device-id` and `x-ratatoskr-device-kind`, the stored kind. The deploy route of a
  site also gets `x-ratatoskr-site-id`.

Tests: `crates/public-api/tests/notes_routes.rs`.

## Bodies and budgets

- Request and response bodies stream through and are never collected in Edge. A client receives the first bytes of
  a file or an event before the service sends the rest, and the order of server-sent events is kept.
- Path and query reach the service byte for byte: no percent-decoding, no change of `%2F`, no removal of a dot
  segment. A path that would leave the prefix or reach `internal` below it is `404`.
- Each route has a class with a body limit and a deadline for the response headers. A larger body is refused
  before the excess reaches the service, also when it declares no length.

| Class | Default body limit | Default header deadline |
|---|---|---|
| `control` | 1048576 bytes | 15 s |
| `stream` | 1048576 bytes | 300 s |
| `transfer` | 104857600 bytes | 300 s |

- `/v1/x`, `/v1/instagram` and `/v1/threads` have the class `control`, because they answer bounded JSON reads from
  their own database. `stream` waits 300 s for headers and is for event streams, and `transfer` also takes 100 MiB
  bodies.

- `public.max_body_bytes` and `public.request_timeout_seconds` must hold the budget of every configured class, and
  the `transfer` budget when a sub-path of the route uses it. Otherwise the configuration is refused.

Tests: `crates/public-api/tests/notes_device_routes.rs`, `crates/core/tests/config_notes_route.rs`.

## An answer before the whole request

A handler can refuse a request without its body. If the connection then closes with bytes that nobody read, the
kernel resets it, and a sender that is still busy loses the answer.

- **From a client:** Edge reads the rest of the body and throws it away, and answers then. It reads at most 67108864
  bytes, for at most 60 s, and waits at most 10 s for the next bytes. A body that declares more is not read. Above
  these limits the answer goes out at once and can be lost. The time limit of the request does not cover this wait.
  Ingest does the same.
- **To a service:** Edge sends a body above 65536 bytes, or of unknown length, with `Expect: 100-continue` and holds
  it until the service answers `100`, which the HTTP server of every service does when its handler starts to read. A
  service that refuses by the headers gets no body, and its refusal reaches the client. After 10 s without any answer
  the body goes out all the same. An `Expect` header of the client is not forwarded.
- A service that refuses in the middle of a body can still lose its answer. Edge then answers `503`
  `edge.upstream_unavailable`.

Tests: `crates/http/tests/early_answer.rs`, `crates/public-api/tests/gateway.rs`.

## Failures

| Cause | Answer |
|---|---|
| The listener cannot be reached | `503` `edge.upstream_unavailable` |
| No response headers in time | `504` `edge.upstream_timeout` |
| The body is above its limit | `413` `platform.request.payload_too_large` |
| The service answers an error that is not a contract envelope | `502` `edge.upstream_invalid_response` |
| The service answers `401` or `407` | `502` `edge.upstream_invalid_response` |
| The service answers a `3xx` other than `304` | `502` `edge.upstream_invalid_response`, without the `Location` header |

- `401` and `407` are never relayed, because Edge has already authenticated the caller and sends no
  `Authorization` header on. The log holds only the class `upstream_unauthenticated` and the route.
- A `304` is relayed, and so is a valid error envelope with any other status.

Tests: `crates/public-api/tests/notes_device_routes.rs`.

## Capabilities and readiness

- `GET /v1/capabilities` has a section for each service, taken from the document of that service. A section shows
  when it was observed and whether and since when it is stale. A failed refresh keeps the last document and marks
  it stale.
- `notes.vaults` is listed to an authenticated caller only when the deployment routes Notes and the database is
  reachable. Notes serves no capability document, so the name does not depend on one.
- `/health/ready` is `200` when the database, the bus, the outbox, the consumers, the archive staging root and the
  startup are healthy and the process is not draining. An unwritable staging root makes it `503`, and so does a
  stopped [relay or consumer](bus-topology.md#the-relay-and-the-consumers-of-edge).
- The checks of the archive receivers do not decide readiness. They stay visible in the body, as
  `dependency_unavailable` when a receiver is down, and in the capabilities. The gauge `platform_readiness` stays
  1.

Tests: `crates/public-api/tests/capabilities.rs`.

## Notes

`/v1/notes` has the class `control`. These paths below `/v1/notes/connections/{id}` use the `transfer` budget and
their own body limits:

| Path | Limit |
|---|---|
| `/changes` | 2 MiB |
| `/manifest` | 32 MiB |
| `/blobs/{token}/chunks/{index}` | 16 MiB, the chunk maximum of the transfer contract |
| other paths under `/blobs` | the `transfer` budget |

A limit never exceeds the `transfer` budget. With a Notes route, the configuration is refused when
`gateway.budgets.transfer.max_body_bytes` is below the largest limit.

Who may call what, with `403` (`platform.auth.forbidden`) and no request to Notes otherwise:

- `/changes`, `/manifest` and `/device-operations` need an active paired device.
- `/blobs` also takes a session of the owner that is not a device, which uploads the content of a write there.
- A device may call only these device paths and `POST /v1/notes/connections`. It cannot list connections, read
  files or the index, set the excluded folders or remove a connection.
- Every other Notes route takes the owner's session, and Notes gets the user claim without a device claim. The
  write, conflict resolution and write-mode routes are Edge handlers too; `docs/specs/notes-write-command.md` of
  `ratatoskr-workspace` describes them.

Tests: `crates/public-api/tests/notes_routes.rs`, `crates/public-api/tests/notes_device_routes.rs`,
`crates/public-api/tests/notes_connect.rs`.

## Connecting a vault

`POST /v1/notes/connections` carries passwords, so Edge handles it outside the generic proxy.

- Edge mints an operation of kind `notes.connection.connect`, streams the body to Notes unchanged with
  `x-ratatoskr-operation-id`, and answers `202` with the operation id.
- No part of the body enters the database, the outbox, the idempotency records, the audit records or the logs.
  There is no `Idempotency-Key`, because the ledger would keep a digest of the body.
- When Notes does not take the connect, the operation is `failed` before Edge answers, with one of these codes:

| Cause | Answer | Operation error |
|---|---|---|
| Notes refuses with an error envelope | the refusal of Notes | the code of Notes, for example `notes.connection.vault_already_connected` |
| Notes cannot be reached | `503` | `edge.upstream_unavailable` |
| Notes does not finish its answer in time | `504` | `edge.upstream_timeout` |
| Any other answer than `202`, a redirect or another success included | `502`, not relayed | `edge.upstream_invalid_response` |
| The request body fails on the way | `400` | `platform.request.invalid` |
| The body streams past the `control` limit | `413` | `platform.request.payload_too_large` |

- The error and the progress entry hold the fixed message `The connect did not complete.` and nothing from the
  answer of Notes except its code.
- The forward and the last write of the operation run in a task that survives a client disconnect. It ends within
  the `control` response budget.
- `POST /v1/notes/connections/` with a trailing slash is `404`, so a connect cannot slip through the generic
  proxy. Other methods at that path are proxied.

Tests: `crates/public-api/tests/notes_connect.rs`, `crates/public-api/tests/notes_connect_log.rs`,
`crates/public-api/tests/notes_routes.rs`.

## Uploading a site draft through Notes

When a site owner uploads a draft, Edge calls the transfer routes of Notes itself. It sends `application/json` to
open and finalize and `application/octet-stream` for the raw chunk. It keeps the content bytes and the claims of
the site owner, and answers `201` with the content digest.

Tests: `crates/public-api/tests/site_upload_media_types.rs`.
