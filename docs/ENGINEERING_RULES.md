# Platform engineering rules

> Owner: `ratatoskr-platform`  
> Last reviewed: 2026-12-23

This file holds the detailed rules that `AGENTS.md` points to. Read the section that matches your
change. The design itself is in [ARCHITECTURE.md](ARCHITECTURE.md), and the decisions are in
[adr/](adr/README.md).

The word is `ingest` wherever it is an identifier: a schema, crate, library, binary, database role or
path prefix. "Ingress" is prose for the activity only
([ADR-0009](adr/0009-one-spelling-for-generic-ingest.md)).

Keep `edge`, `ingest` and `scheduler` separable as binaries, and share only narrow platform
primitives between them. A global application service that imports every domain client would make
Platform the universal backend it must not become.

## Edge

Edge authenticates users and devices, validates requests, enforces rate, size, ownership and
capability policy, creates operations and commands, serves authorized projections, streams progress,
relays OAuth callbacks, and publishes OpenAPI, capabilities, health and version metadata.

- Edge does not scrape a URL, start Chromium, run Git, call an LLM for domain work, synchronize a
  provider account, parse a ChatGPT or Claude export, or wait inside a request for a long worker. The
  owning service does that work behind an operation.
- Edge does not call every service for one page, and does not join private service schemas as a read
  model. A cross-domain view needs its own projection or query contract, with a stated owner and a
  stated staleness.
- A domain crate defines its own error enum and converts it into `platform_core::PlatformError` with
  `From` at the HTTP boundary. It does not implement `IntoResponse` for an error, build an
  `ErrorEnvelope` for a response, or return a bare `StatusCode` as an error.
  `platform_http::fault::render` authors every error that Platform answers, so that no internal detail
  has a path into a response body. Two uses are not covered. The files in `crates/operations` that
  `crates/http/tests/public_faults.rs` lists build an envelope as stored operation data, and
  `platform_http::preserve_contract_error` keeps the contract error of a downstream service, which
  includes the `sites.site_not_found` answer.
- Trust no inbound header that Platform did not mint, because the tunnel ends TLS and rewrites headers,
  so an attacker influences the set that arrives. Two exceptions exist. A valid `traceparent` continues
  its trace and authorizes nothing ([ADR-0007](adr/0007-correlation-identity-and-trace-context.md)).
  `X-Ratatoskr-Client-IP` selects a rate-limit bucket only, and only on a connection from
  `sites.gateway_peer` ([ADR-0017](adr/0017-public-route-class.md)).
- A client never sees internal topology, a raw provider error, a stack trace or a storage path.
- Do not change public behaviour only for an undocumented client dependency. Change the contract and
  the affected clients through a changeset.
- Document each new endpoint, permission, command and operation state in the same change.

## Operations

An operation is Platform's projection of work that runs elsewhere
([ADR-0002](adr/0002-operation-state-machine-and-progress-semantics.md)). It holds identity, owner,
kind, correlation, idempotency key, state, ordered progress, a user-safe message, a stable error code,
result references, times and audit context.

- Reports arrive at least once and in any order. The projection is idempotent and rejects a stale
  report that would move the state back.
- Only the service that the operation was dispatched to may report on it. The authority table is in
  `crates/operations/src/authority.rs`, and a new kind needs a row there. Section 11.2 of
  [ARCHITECTURE.md](ARCHITECTURE.md) has the rules and the exception for `ai_archive.import`.
- Store a result reference, not a full private payload, when the reference is enough.

## Commands and events

- Use the contract types from `ratatoskr-contracts`. Do not define a second shape for a message here.
- Publish a command through the transactional outbox, in the transaction that creates the work.
  Process a report through the inbox, so that a redelivery changes nothing.
- Keep the correlation and causation IDs of the message that caused the work.
- Make every state transition repeatable, and do not promise exactly-once execution in the API.
- Separate a transient infrastructure failure, which is retried with backoff, from a permanent
  validation or policy failure, which is not.
- The relay and the consumers come from `ratatoskr-service-runtime`. Do not write a second loop that publishes
  or consumes: add a handler and a row to the table in `crates/eventing/src/stream.rs`.
- A message that can never go out stays in a dead-letter state with its last error, so an operator can diagnose it.
- The end of an operation withdraws its command that did not go out.

## Ingest

Ingest authenticates a generic source, checks size and type, normalizes the input into a stable
command, assigns idempotency and correlation, stores only its own state, and answers quickly.

It does not extract articles, summarize, synchronize social accounts or run GitHub backup. Telegram
Bot API updates, callback and dialogue state, Mini App validation and message projections belong to
`ratatoskr-telegram`, which owns the bot secret.

## Scheduler

Scheduler decides only when to request work. It does not import a provider SDK, call a provider API,
run a domain use case, own domain retry state, change a service's tables, or become a general
background worker. The receiving service owns execution, concurrency, retries and provider-specific
scheduling limits.

## Identity and authentication

- The primary identity of a user is a Ratatoskr UUID, never a Telegram ID, GitHub ID, email address or
  provider account ID. A provider identity links to it through an explicit verified mapping.
- A device credential is scoped, revocable and rotated, and a client keeps it in the secure storage of
  its platform ([ADR-0016](adr/0016-device-credential-model.md)).
- Sessions are short-lived where that is practical. State the refresh and revocation behaviour of
  each kind.
- OAuth `state`, PKCE, nonce, callback-user binding and scope checks are mandatory where the flow has
  them. Platform may coordinate a callback, but transfers a credential only to the owning provider
  service, through the protected internal flow
  ([ADR-0012](adr/0012-oauth-callback-relay.md)). For a provider callback the owning service issues
  `state` and does the PKCE and scope checks, because Platform holds no client registration.
- Validate a webhook or a callback before it creates an operation. Use a constant-time comparison
  where secret validation requires it.
- Enforce object ownership on reads, progress streams, retries and cancellation.
- Record each security-relevant external write and each consent decision in the audit trail.
- Apply limits on body, file, decompression and rate before expensive work. Treat a URL or an
  uploaded archive as an untrusted reference, and pass it to the safe processor of its owner.

## Data and schema

- Platform writes only its own schemas. A cross-schema foreign key or write is forbidden, because it
  would tie the release of one service to the tables of another.
- If a feature needs a field that another service owns, change that service's contract. Do not add a
  shadow copy here without an explicit projection design.
- A schema change edits `schema.sql`, which applies to a fresh database in one batch.
  `Database::apply_schema` applies it only when the `identity` schema is absent, so a second start
  changes nothing, and an edit never reaches a database that already has the schema. State in the
  change what data is lost, and recreate the database.
- Audit and event records that security or idempotency needs are not deleted as incidental cleanup.
  [DATA_MODEL.md](DATA_MODEL.md) states what the retention sweep may remove.
- Request acceptance stays compatible across a full stop-start upgrade.

## Dependencies

The change that introduces a runtime dependency also adds, in the same pull request:

- its development service in `compose.yaml`;
- its unit or service in `deploy/`;
- its command family in `DEVELOPMENT.md`;
- a test that fails when the dependency is absent or misconfigured.

Do not add a dependency to the local stack before code connects to it, and never to `compose.yaml`
alone. That file is not a deployment artifact, and the event bus once reached milestone 7 fully
depended on and absent from the target host.

## Telemetry

Every accepted request and published command carries a request ID and correlation ID, which are one
server-minted value today ([ADR-0007](adr/0007-correlation-identity-and-trace-context.md)), the
authenticated user or device in a non-sensitive form, the operation ID when one exists, and the trace
context.

Telemetry covers:

- API latency and errors;
- command acceptance and outbox lag;
- operation age and terminal state;
- inbox duplicates and stale progress reports;
- scheduler trigger lag;
- rate-limit and authorization decisions, without sensitive data.

Every metric label comes from a closed set. The metric names are in `platform_telemetry::metrics::ALL`,
and the coverage table is in [DEVELOPMENT.md](../DEVELOPMENT.md). A log is evidence for a diagnosis,
never the source of an operation's state.

## Tests

[TESTING.md](TESTING.md) lists the required suites. For a new surface, cover the ones that apply:

- the ownership and authorization matrix, and the rate and size limits;
- idempotent replay, and operation reports that arrive twice or out of order;
- the outbox and the inbox against real PostgreSQL and NATS;
- webhook, OAuth callback and assertion validation;
- a scheduler test that proves it only publishes commands;
- the OpenAPI document and the contract fixtures;
- a representative workflow through the workspace.

Never use a real provider credential or personal production data in a fixture.

## Pull requests

- Keep Edge, Ingest and Scheduler changes separate by concern, and keep a public API change out of an
  unrelated infrastructure refactor, because each has its own risk and rollback.
- State whether the change is backward compatible. Add schema and rollout notes when it changes
  persistence or a contract.
- Do not merge a producer-only breaking change before the consumers can handle it.
- Do not commit a secret, a local endpoint or a temporary cross-repository path override.
