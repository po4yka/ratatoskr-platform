# Ratatoskr Platform

`ratatoskr-platform` provides the public control plane for Ratatoskr: identity, authentication, the Edge API, long-running operation tracking, generic ingestion entrypoints, and deterministic scheduling.

> **Status:** every milestone of `docs/IMPLEMENTATION_PLAN.md` is implemented. The three binaries (`ratatoskr-edge`, `ratatoskr-ingest`, `ratatoskr-scheduler`) provide the public capture and operation APIs, generic webhook ingest, operation projection and SSE delivery, periodic command publication, and the single-host deployment profile. Milestone 10 ran the capture, webhook, and scheduled-command slice through the deployed PostgreSQL and JetStream services on the target host. The detailed current inventory and remaining absences are recorded in `DEVELOPMENT.md`.

> [!IMPORTANT]
> **Ratatoskr is in development.** No database holds data that has to survive a schema change.
> While this status holds, these two rules replace what the documents below plan:
>
> - the API and the database keep their first version. There is no `v2` and no later major
>   version.
> - the database has no migrations. One schema definition exists, and a schema change edits it in
>   place.
>
> Only the repository owner changes this status.

## Role in Ratatoskr

Ratatoskr services are intentionally isolated by bounded context. Platform is the stable public boundary through which web, mobile, browser-extension, export-agent, MCP, and other trusted clients interact with the system.

The repository contains three deployable Rust binaries — `ratatoskr-edge`, `ratatoskr-ingest` and `ratatoskr-scheduler` — under `services/`.

The crate layout is documented once, in [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) S3, which marks the crates that exist today. A second listing here would be a third layout in a third document, so this README no longer carries one. (The earlier listing here disagreed with S3; recorded as open question Q1 in `DEVELOPMENT.md`.)

### `ratatoskr-edge`

The Edge service owns:

- the public REST API;
- user, device, and client authentication;
- request idempotency;
- operation creation and status projections;
- Server-Sent Events progress delivery;
- public OpenAPI and capability discovery;
- anonymous sanitized status and owner-authorized operational inspection;
- rate limits, audit context, and safe error envelopes.

It accepts work, validates authority, creates an operation, publishes a command, and returns promptly. It does not run scraping, Git, provider synchronization, or LLM inference inline.

### `ratatoskr-ingest`

The generic ingest process normalizes a generic source into a platform command. The implemented adapter is the authenticated webhook, `POST /v1/ingest/webhooks/{source_id}`. Drop-folder notifications and other generic sources are possible later adapters and do not exist yet. RSS and Atom feeds belong to Edge ([ADR-0020](docs/adr/0020-feed-reading.md)).

Provider-specific integrations with their own credentials or interaction state remain independent services. In particular, Telegram Bot API and Mini App behavior belongs to `ratatoskr-telegram`, not to a generic platform adapter.

### `ratatoskr-scheduler`

The scheduler is deliberately thin. It publishes commands according to configured schedules and owns no domain orchestration:

```text
github.sync.requested.v1
channel_digest.schedule.occurrence_requested.v1
```

Workers in the owning bounded context decide what work is due and how it should be performed.

## Data ownership

Platform owns its own PostgreSQL schemas, expected to include:

```text
identity.*
operations.*
platform_ingest.*
```

All three exist in `schema.sql`. The generic-ingress schema is spelled `platform_ingest`, and so are the crate, the library, the binary, the database role of `docs/ARCHITECTURE.md` S18 and the `/v1/ingest` path prefix: [ADR-0009](docs/adr/0009-one-spelling-for-generic-ingest.md) settled the contradiction this README used to record as open question Q2. "Ingress" survives in prose, where it names the activity rather than an identifier.

Typical records include:

- internal users and linked external identities;
- trusted devices and client registrations;
- short-lived sessions and refresh-token families;
- idempotency records;
- operations and progress events;
- ingress submissions and routing decisions;
- audit records;
- transactional outbox and consumer inbox entries.

Platform never writes directly to GitHub, Vault, Extractor, Knowledge, social, Telegram, or AI-archive schemas. Domain results are referenced using opaque identifiers and projected from service APIs or events.

## Long-running operations

Every user-visible action that may outlive one HTTP request is represented as an operation:

```text
accepted
queued
running
succeeded
partially_succeeded
failed
cancelled
```

An operation may expose:

- a stable `operation_id`;
- current phase and bounded progress;
- user-safe status text;
- structured retryability;
- result references;
- warnings and truthful partial-success data;
- correlation and causation identifiers.

Example request:

```http
POST /v1/captures
Idempotency-Key: 018f...
```

```json
{
  "url": "https://example.com/article"
}
```

Example response:

```json
{
  "operation_id": "018f...",
  "status": "accepted"
}
```

The corresponding provider service and Knowledge service progress the operation asynchronously through versioned events.

Pending work can be stopped and surveyed without guessing identifiers:

```http
POST /v1/operations/{operation_id}/cancel
GET /v1/operations?state=running&kind=content.capture.submit&limit=20
```

Cancelling a live operation records a stop request, delivers it to the executing service over the bus, and answers with the operation's current state — the status becomes `cancelled` only when that service confirms it stopped. Cancelling an already-finished operation returns its outcome as plain truth. The listing is scoped to the caller, filtered exactly, paginated by an opaque cursor that cannot shift under concurrent writes, and carries lifecycle facts without result or error payloads.

## Commands and events

Platform publishes capture commands and consumes operation reports through contracts from
`ratatoskr-contracts`:

```text
cmd.content.capture.requested.v1
cmd.platform.operation.cancel_requested.v1
evt.platform.operation.reported.v1
```

Domain services publish `platform.operation.reported.v1`; Platform consumes those reports to update
the public projection. Platform also owns the full-snapshot
`platform.operation.progressed.v1` contract, but does not publish that event today because clients
read the projection through REST and SSE. Open question Q3 in `DEVELOPMENT.md` records this resolved
ownership split.

`cmd.content.capture.requested.v1` is a typed contract `CommandEnvelope` (producer
`ratatoskr-platform`) whether it comes from `POST /v1/captures`, from `POST /v1/captures/blobs` (a
Telegram Mini App session naming a PDF the Telegram service stored, by reference), from
`/v1/captures/files` (a PDF file that a client sends in chunks) or from the webhook adapter. The channel-digest commands are typed envelopes too, and so is the scheduler's
digest occurrence. AI archive acceptance for a provider is open only while the receiver's own
capability document says it serves `ai_archive.receipt` for that route; the probe is the single
loopback request that needs no minted claims ([ADR-0015](docs/adr/0015-edge-routing-model.md)).

Commands use at-least-once delivery through NATS JetStream. Platform uses transactional outbox/inbox records, globally unique event IDs, and idempotent state transitions. Exactly-once execution is not assumed.

## Authentication model

The public boundary supports:

- browser sessions in a secure, HTTP-only cookie, opened with a one-time code from the Telegram bot
  ([ADR-0018](docs/adr/0018-browser-session.md)) or with a passkey ([ADR-0019](docs/adr/0019-passkeys.md));
- device-bound mobile and extension tokens, enrolled with a primary-session pairing code and a
  device-root credential plus rotating session credentials ([ADR-0016](docs/adr/0016-device-credential-model.md));
- scoped machine credentials for local agents enrolled by that same pairing flow;
- short-lived identity assertions from provider integrations;
- explicit consent records for external write operations;
- owner-scoped device/session listing, revocation, and session-family rotation.

Provider access and refresh tokens remain in the provider-owning service. Edge receives only the minimum signed result required to bind an external identity or authorize a workflow.

Telegram Mini App authentication follows the same rule: `ratatoskr-telegram` validates raw Telegram `initData` using the bot secret and returns a short-lived signed identity assertion; Platform creates the Ratatoskr session.

## Public API principles

- Public clients communicate only with Edge.
- APIs are versioned in the path, and the public OpenAPI document is generated FROM the routes (ADR-0006).
- Long work returns `202 Accepted` plus an operation identifier.
- Mutation endpoints require idempotency keys.
- Capabilities are discoverable at runtime so clients do not assume every optional service is deployed.
- Internal service topology is never exposed as a client contract.
- Provider-specific credentials and raw errors are not returned to clients.

`GET /v1/capabilities` answers with the API version, the client-version floors and the capabilities available to the caller:

```json
{
  "api_version": "1.0",
  "minimum_client_versions": { "web": "1.0", "mobile": "1.0" },
  "capabilities": ["content.submit", "library.read_state", "library.search"]
}
```

The array is short because the vocabulary is closed and holds only names this build serves a route for. [ADR-0008](docs/adr/0008-capability-discovery.md) records why: a name on that list is a promise the route tree has to keep, so `github.catalog` and its siblings enter it in the pull request that adds the routes behind them, not before. A capability is reported when the deployment has the components it needs, those components answered their last health probe, and the caller is authorized for it — so `content.submit` disappears from a deployment with no event bus, whose captures would be accepted and never published.

The session-authenticated library façade serves `GET /v1/library/search` and idempotent
`PUT /v1/library/items/{analysis_id}/read-state`. Edge derives Knowledge tenant authority only from
the authenticated internal user, bounds every request and response, and exposes minimized result
summaries rather than the loopback owner's schema or errors. `library.search` and
`library.read_state` appear only while the database-backed session path and the last background
Knowledge observation is healthy. That observation accepts only a document naming service
`knowledge` and declaring both `library.search` and `library.read_state`; a reachable endpoint with
a partial or unrelated document cannot enable either route family. The cross-repository contract is
`docs/specs/library-search-read-state.md` of `ratatoskr-workspace`.

`/v1/library/questions` passes questions in natural language to Knowledge and shows their answers with the
cited passages. `library.ask` appears only while Knowledge takes questions
([docs/specs/library-questions.md](docs/specs/library-questions.md)).

A user deletes an item of the library, has it analysed again or brings a deleted source back. Edge repeats a deletion at
Knowledge and the Extractor until nothing is left ([docs/specs/library-deletion.md](docs/specs/library-deletion.md)).

`notes.vaults` appears while the database is reachable and the deployment routes the notes service
(`RATATOSKR__GATEWAY__ROUTES__NOTES__*`). The notes service serves no capability document, so the
name follows the route and not a sample of notes.

`channel_digests.manage` appears while the database is reachable, the bus and
`RATATOSKR__CHANNEL_DIGESTS__LISTENER` are configured, and the digest service answered the last background
probe as ready ([docs/specs/channel-digests.md](docs/specs/channel-digests.md)).

`feeds.manage` appears while the database is reachable, the bus and `RATATOSKR__FEEDS__READER__LISTENER` are
configured, and the feed reader of the extractor answered the last background probe
([docs/specs/feeds.md](docs/specs/feeds.md)).

`sites.manage` appears while the database is reachable and the deployment routes the sites service
(`RATATOSKR__GATEWAY__ROUTES__SITES__*`), by the same rule. The routes behind it still need the owner
(ADR-0017).

`social_exports.instagram` and `social_exports.threads` appear while Edge can stage a Data Export, the
service of the provider answers its probe as a receiver, and the operation reports are read
([docs/specs/social-export-acceptance.md](docs/specs/social-export-acceptance.md)).

`ai_archives.chatgpt` and `ai_archives.claude` appear by the same rule for the importer of that provider, and only for
a caller that may upload: a browser session or an export agent
([docs/specs/ai-archive-acceptance.md](docs/specs/ai-archive-acceptance.md)).

`sessions.passkeys` appears while the database is reachable and `RATATOSKR__IDENTITY__PASSKEY_RP_ID` is
set (ADR-0019). The sign-in page has no session and cannot read the capabilities, so it learns the same
from the `404` of the challenge route.

A site that the owner approved can open a site owner session for its own hostname (ADR-0017;
workspace change `add-site-owner-editing-and-live`). The primary session issues a one-time code, and
the site exchanges it with its PKCE verifier for a `__Host-` cookie that is valid only for that site:

```text
POST /v1/sites/{site}/sign-in-codes                       primary session
POST /v1/sites/{site}/sessions                            the code and the verifier
POST /v1/sessions/revoke-site                             primary session
GET  /v1/sites/{site}/events                              anonymous, or the site owner session
GET  /v1/sites/{site}/drafts/pages/{slug}                 draft.read
GET  /v1/sites/{site}/drafts/sources/{source_ref}         draft.read
POST /v1/sites/{site}/drafts/sources/{source_ref}/blobs   notes.edit
POST /v1/sites/{site}/edits                               notes.edit
GET  /v1/sites/{site}/conflicts/{conflict_id}             notes.edit
POST /v1/sites/{site}/releases                            live.release
GET  /v1/sites/{site}/library                             library.read
GET  /v1/sites/{site}/knowledge/search                    knowledge.search
```

Each route of the site owner session needs the cookie, `X-Ratatoskr-Site-Request` and the site's
`Origin` on a state change, and a capability in the site's effective set: the capabilities that the
owner approved and that the active manifest declares. An edit names its content by a notes
`BlobRef` from the upload route and becomes one `cmd.notes.file.write_requested.v1` with the origin
`site:<site id>`; Edge publishes no build command for it. The owner's library and knowledge search
answer what `GET /v1/library/search` answers, and name no tenant.

`GET /v1/status` is the anonymous public availability surface. It returns four stable groups: API,
storage, command delivery, and connected services. Cached observations supply every value. It preserves
`degraded`, `unavailable`, `unknown`, and stale states, sets `Cache-Control: no-store`, and never
returns service names, addresses, raw capability documents, diagnostics, identifiers, or user data.
It is not the operator listener: `/health/ready`, `/metrics`, and `/version` remain private operator
routes and are not exposed on the public listener.

An identity holding the live `platform.owner` grant receives three additional capabilities and may
read the bounded operational routes:

```text
GET /v1/admin/operations
GET /v1/admin/operations/{operation_id}
GET /v1/admin/schedules
GET /v1/admin/audit-events
```

Every request re-reads the grant, so revocation takes effect on the next request and a grant
lookup failure returns no privileged data. These projections contain lifecycle facts, stable safe
failure codes, schedule status, and fixed audit columns only; command payloads, cron configuration,
credentials, request bodies, raw errors, and diagnostics never enter the queries. Operators
provision `platform.owner` out of band through the existing identity grant mechanism. No public
route grants it, and the browser cannot promote itself.

## Security invariants

1. Edge does not retain GitHub, X, Instagram, Threads, ChatGPT, Claude, or Telegram provider secrets.
2. Long-running work is never executed inside request handlers.
3. Every external write requires an authenticated principal and explicit authority.
4. Idempotency state is persisted before commands can be replayed.
5. User-safe errors do not expose secrets, raw provider payloads, or internal topology.
6. All sessions, identity links, consent changes, and privileged operations are auditable.
7. Cross-schema writes are prohibited.
8. Scheduler jobs publish commands but do not import domain repositories or clients.
9. Owner presentation in a client is not authorization; every admin request checks the live
   `platform.owner` grant at Edge.

## Observability

The binaries emit structured `tracing` logs, OpenTelemetry spans, and bounded-cardinality
metrics. `platform_telemetry::metrics::ALL` is the canonical implemented-name inventory;
`DEVELOPMENT.md` maps every S16 requirement to its publication point.

Correlation IDs connect client requests, operations, commands, domain events, and downstream notifications. Every request is given one server-side, returned in `x-correlation-id`; see [ADR-0007](docs/adr/0007-correlation-identity-and-trace-context.md).

## Non-goals

- Article extraction or browser control.
- LLM prompts, embeddings, or semantic search.
- GitHub synchronization or Git execution.
- Telegram dialogue state and Bot API dispatch.
- Provider OAuth token ownership.
- Direct access to another service's database schema.
- A public multi-tenant SaaS control plane in the initial version.

## Initial milestones

The authoritative sequence is `docs/IMPLEMENTATION_PLAN.md`.

1. Create the Rust workspace, typed configuration, errors, telemetry, and health endpoints. **(implemented)**
2. Implement the `identity` schema. **(implemented)**
3. Implement the `operations` schema and state machine. **(implemented)**
4. Add the transactional outbox/inbox and NATS identities and subjects. **(implemented)**
5. Implement the authenticated capture API and idempotency. **(implemented)**
6. Project operation reports and expose SSE. **(implemented)**
7. Add capabilities and generic ingest. **(implemented)**
8. Add the Telegram assertion exchange. **(implemented)** The OAuth callback facade of this step was removed again ([ADR-0012](docs/adr/0012-oauth-callback-relay.md)).
9. Add thin Scheduler publication and the single-host deployment profile. **(implemented)**
10. Build the `linux/arm64` artifact and run the first end-to-end slice on the deployment target. **(implemented)**

## Workspace integration

`ratatoskr-workspace` pins Platform at an exact commit together with the other repositories of the system, and its harness runs the cross-repository checks against that pin: the port allocation, the NATS ACL (each service's vendored copy of its stanza must equal this repository's `deploy/nats/ratatoskr.conf`), the fixed JetStream durables, and the Edge upstreams (every route Edge forwards to must be bound by the service that owns it). No checked-in cross-service smoke exists yet (the Round 2 native smokes were run by hand), so this README makes no end-to-end claim about the whole system. Platform remains independently buildable and testable and needs no workspace checkout to build. Cross-repository changes involving the public API use an explicit changeset.

## Project status

Every milestone of `docs/IMPLEMENTATION_PLAN.md` is implemented, and milestone 10 ran the first end-to-end slice on the deployment target: three systemd units on a Raspberry Pi 5, one command shape from three producers, onto a real `JetStream`. Two of the three binaries serve public routes; `ratatoskr-scheduler` binds only its operator listener and publishes periodic commands from `operations.schedules`. The single-host deployment profile is in `deploy/`. Present since the post-milestone debts sweep: per-actor rate limiting on both public surfaces (a token bucket behind authentication, the contract 429 fault, and its decision counter), an on-host backup (`deploy/backup/`, daily dump to NVMe), and an encrypted S3-compatible off-host recovery set with a weekly restore drill on a non-Ratatoskr verifier host. Present since ADR-0014: stale-operation reconciliation — `ratatoskr-edge` fails an operation that shows no sign of life for a day with the stable code `platform.operation.stale`. Present since ADR-0016: registered-device credentials, pairing, and owner-scoped session/device lifecycle management. What remains: operation-history retention, which no milestone owns, and a running alert engine. The bus alert rules exist in `deploy/monitoring/ratatoskr-bus-alerts.rules.yml`, but nothing in this repository starts an engine that evaluates them. `DEVELOPMENT.md` states what is present and what is absent, command family by command family.

Every accepted decision is binding: [ADR-0002](docs/adr/0002-operation-state-machine-and-progress-semantics.md) (operation state machine), [ADR-0003](docs/adr/0003-service-identity-and-producer-name.md) (one wire producer identity for all three binaries), [ADR-0004](docs/adr/0004-migration-layout-and-query-checking.md) (one schema definition and runtime-checked queries), [ADR-0005](docs/adr/0005-nats-subjects-and-delivery.md) (NATS subjects and delivery), [ADR-0006](docs/adr/0006-public-api-versioning-and-openapi.md) (REST versioning, and who owns the public `OpenAPI` document), [ADR-0007](docs/adr/0007-correlation-identity-and-trace-context.md) (correlation identity and trace context), [ADR-0008](docs/adr/0008-capability-discovery.md) (what a capability is computed from), and [ADR-0009](docs/adr/0009-one-spelling-for-generic-ingest.md) (one spelling for generic ingest), [ADR-0010](docs/adr/0010-single-node-deployment.md) (one process per role, and why the locks stay), [ADR-0011](docs/adr/0011-identity-assertion-trust-model.md) (what an identity assertion is), [ADR-0012](docs/adr/0012-oauth-callback-relay.md) (withdrawn: Platform relays no OAuth callback), [ADR-0013](docs/adr/0013-single-host-deployment-profile.md) (the single-host deployment profile), [ADR-0014](docs/adr/0014-stale-operation-reconciliation.md) (stale-operation reconciliation), [ADR-0015](docs/adr/0015-edge-routing-model.md) (Edge routing to domain services), [ADR-0016](docs/adr/0016-device-credential-model.md) (device credentials and lifecycle), [ADR-0017](docs/adr/0017-public-route-class.md) (the public and site route classes), and [ADR-0018](docs/adr/0018-browser-session.md) (the browser session and its sign-in code).
