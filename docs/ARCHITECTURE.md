# Ratatoskr Platform Architecture

> Status: implemented architecture. Milestones 1 through 10 are implemented. Statements explicitly
> marked as future work remain target boundaries rather than claims about current behavior.

## 1. Purpose

`ratatoskr-platform` is the public control plane for Ratatoskr. It accepts user and device requests, authenticates actors, creates durable operations, normalizes generic ingress, schedules periodic commands, and exposes stable public API projections.

The repository contains three closely related deployables:

- `ratatoskr-edge` — public HTTP API, authentication, capabilities, operations, and progress delivery;
- `ratatoskr-ingest` — generic ingress normalization for non-provider-specific sources;
- `ratatoskr-scheduler` — periodic command publication without embedded domain logic.

Platform does not execute scraping, Git backup, LLM analysis, social synchronization, Telegram dialogue handling, or AI archive parsing.

## 2. Architectural position

```mermaid
flowchart LR
    Web[Web]
    Mobile[Mobile]
    Extension[Browser extension]
    ExportAgent[Export agent]
    Telegram[Telegram service]
    Edge[ratatoskr-edge]
    Ingest[ratatoskr-ingest]
    Scheduler[ratatoskr-scheduler]
    Bus[(NATS JetStream)]
    Domains[Domain services]
    Ops[(operations schema)]

    Web --> Edge
    Mobile --> Edge
    Extension --> Edge
    ExportAgent --> Edge
    Telegram --> Edge
    Edge --> Ops
    Edge --> Bus
    Ingest --> Ops
    Scheduler --> Ops
    Bus --> Domains
    Domains --> Bus
    Bus --> Edge
```

Public clients communicate only with Edge. Provider-specific services own provider credentials and upstream semantics.

## 3. Repository structure

```text
ratatoskr-platform/
├── crates/
│   ├── api-doc/
│   ├── core/
│   ├── eventing/
│   ├── http/
│   ├── idempotency/
│   ├── feeds/
│   ├── identity/
│   ├── ingest/
│   ├── nats-profile/
│   ├── operations/
│   ├── persistence/
│   ├── public-api/
│   ├── scheduling/
│   └── telemetry/
├── services/
│   ├── edge/
│   ├── ingest/
│   └── scheduler/
├── deploy/
├── openapi/
├── tools/openapic/
├── schema.sql
└── docs/
```

This is the implemented repository structure. Tests remain next to their owning crate or service;
cross-cutting deployment artifacts live under `deploy/`, and `openapi/openapi.json` is generated from
the route tables and checked for drift.

Service binaries may share platform primitives, but they must not become one universal worker with all domain dependencies.

## 4. Bounded context

### 4.1. Owned data

Platform owns:

- internal user identity;
- registered devices and sessions;
- public authentication state;
- authorization grants and role projections;
- operation records and progress history;
- API idempotency records;
- generic ingress receipts;
- capability projection;
- audit context for public actions;
- transactional outbox/inbox for Platform-owned events.

Recommended schemas:

```text
identity.*
operations.*
platform_ingest.*
```

### 4.2. Data not owned

Platform does not own:

- extracted documents;
- summaries or embeddings;
- GitHub repositories, stars, or tokens;
- Git mirrors and snapshots;
- X, Instagram, Threads, OpenAI, Anthropic, or Telegram credentials;
- provider-specific synchronization checkpoints;
- domain-service tables.

Cross-schema writes and shared ORM entities are prohibited.

## 5. Edge architecture

### 5.1. Request pipeline

```mermaid
sequenceDiagram
    participant C as Client
    participant E as Edge
    participant DB as Platform DB
    participant N as NATS
    participant D as Domain service

    C->>E: POST command with idempotency key
    E->>E: authenticate and authorize
    E->>DB: reserve idempotency key
    E->>DB: create operation and outbox record
    E-->>C: 202 Accepted with operation_id
    DB-->>N: publish command from outbox
    N->>D: deliver command
    D-->>N: progress/result events
    N->>E: operation projection events
    E->>DB: update operation projection
    C->>E: GET/SSE operation
    E-->>C: current status/result
```

The API acknowledges durable acceptance, not completion.

### 5.2. HTTP layers

A request passes through:

1. request ID and trace context;
2. transport limits and timeouts;
3. authentication;
4. authorization;
5. CSRF/origin checks where applicable;
6. idempotency reservation;
7. payload validation;
8. application command handler;
9. transactional operation/outbox write;
10. response mapping and audit record.

Business handlers receive validated actor, tenant, and request context. They never parse credentials directly from headers.

### 5.3. Public API principles

- versioned `/v1` resource-oriented routes;
- OpenAPI as the public client contract;
- `Idempotency-Key` on retriable mutations;
- `202 Accepted` for asynchronous work;
- stable machine-readable errors;
- cursor pagination;
- explicit filtering and capability checks;
- no direct exposure of internal NATS subjects or database IDs;
- no synchronous fan-out to many domain services for ordinary page loads.

### 5.4. Operations

Operation states:

```text
accepted
queued
running
succeeded
partially_succeeded
failed
cancelled
```

Operation data includes:

- operation ID and kind;
- owner user;
- idempotency key;
- correlation and causation IDs;
- current stage;
- optional progress metadata;
- structured result references;
- warnings and errors;
- timestamps;
- retryability and cancellation state.

An operation projection is updated idempotently from domain events. Duplicate or out-of-order events cannot regress a terminal status.

### 5.5. Progress delivery

Preferred public transport:

- Server-Sent Events for operation updates;
- polling fallback;
- WebSocket only for scenarios that require bidirectional real-time communication.

SSE connections read from persisted operation state and transient notifications. The event bus is not exposed directly to clients.

## 6. Identity and authentication

### 6.1. Identity model

Internal user UUIDs are independent of Telegram IDs, GitHub IDs, email addresses, or provider account IDs.

```text
users
identities
registered_devices
sessions
refresh_tokens
identity_assertions
browser_sign_in_codes
passkeys
revocations
```

A provider integration maps an external identity to an internal user but does not replace internal identity.

### 6.2. Session types

- browser session;
- registered mobile or extension device token;
- short-lived Telegram Mini App session;
- service-to-service identity;
- optional personal API token;
- site owner session (`site_owner`, changeset SITE-027 of `ratatoskr-workspace`).

Each type has separate audience, lifetime, rotation, and revocation semantics.

The browser session is implemented ([specs/browser-sessions.md](specs/browser-sessions.md), ADR-0018).
Its rules:

- Audience `<listener audience>:web`. The credential is only in the cookie `__Host-ratatoskr-session`,
  and an unsafe method also needs `X-Ratatoskr-Web-Request: 1` and the `Origin` of the web client.
- The Telegram service gets a single-use, five-minute code for a linked user, and the browser exchanges
  it for the session.
- Lifetime seven days from the last refresh and 30 days from the sign-in. A refresh replaces the
  credential in place.
- A passkey opens the same session ([specs/passkeys.md](specs/passkeys.md), ADR-0019). Only a browser
  session that signed in at most ten minutes ago adds one, and the code stays the recovery.

The site owner session is implemented. Its rules:

- Audience `site:<site id>`. Edge accepts it only on a site-origin route or on the release route
  of that same site, and only from the cookie `__Host-ratatoskr-site`. Edge reads that cookie on no
  other route.
- The owner gets it through an authorization code with PKCE, which the owner's primary session
  approves. The code is single-use and lives 60 seconds.
- Absolute lifetime 12 hours, idle timeout 1 hour, and no refresh token. Each sign-in makes a new
  session.
- It carries only the capabilities of the site's approved manifest that the active manifest still
  declares.
- The owner can list and revoke these sessions per site. Withdrawing the site's approval revokes
  all of them in the same transaction.

### 6.3. Telegram identity assertion

`ratatoskr-telegram` validates raw Mini App `initData` because it owns the bot token. It returns a short-lived signed assertion bound to an internal user and intended Edge audience. Edge exchanges that assertion for a short-lived Platform session.

Platform never receives the Telegram bot token.

### 6.4. Provider accounts

Platform takes no part in the authorization at a provider. It has no callback route, and it never receives an authorization code or a provider token. The service that owns the provider:

- generates and validates provider-specific state;
- exchanges authorization codes;
- stores encrypted tokens;
- records granted scopes.

An account is connected with an operator command of that service, not through Edge. [ADR-0012](adr/0012-oauth-callback-relay.md) says why the former callback relay is gone.

## 7. Authorization

Authorization combines:

- authenticated actor;
- internal user/tenant ownership;
- device or session capabilities;
- requested action;
- resource projection or owning-service decision;
- provider write consent where applicable.

A successful authentication does not imply permission to read every archived object.

Platform authorization rules cover public resources and commands. Domain services revalidate ownership for sensitive internal commands rather than trusting unverified payload fields.

## 8. Idempotency

### 8.1. Public mutations

The idempotency key is scoped by actor, route, and operation kind. Platform stores:

- key hash;
- request fingerprint;
- operation ID;
- response status/reference;
- expiry.

Reusing a key with a different payload is rejected. Retrying the same payload returns the original operation. After the expiry the key is free, and a request with it is new work.

### 8.2. Event processing

Platform assumes at-least-once delivery:

- transactional outbox for commands/events;
- inbox or processed-event record for consumers;
- unique event IDs;
- monotonic operation transitions;
- retry with bounded backoff;
- dead-letter handling.

## 9. Ingest architecture

`ratatoskr-ingest` handles generic sources that do not justify their own provider repository.

Potential adapters:

- generic webhooks;
- drop-folder or email notifications;
- simple URL submission normalization;
- legacy import entrypoints.

RSS and Atom feeds are not here. Edge decides when to read one, and `ratatoskr-extractor` reads it (ADR-0020).

It performs:

1. source authentication or signature validation;
2. receipt deduplication;
3. safe metadata normalization;
4. target bounded-context routing;
5. command publication;
6. receipt status projection.

It does not fetch article bodies, run browsers, summarize content, or retain provider credentials for dedicated services.

Telegram is a separate repository because it owns a bot identity, dialogue state, callbacks, Mini App authentication, and outbound message projections.

## 10. Scheduler architecture

Scheduler is a thin command publisher.

```text
schedule definition
-> due trigger
-> acquire schedule lease
-> create deterministic occurrence ID
-> publish command through outbox
-> record outcome
```

Examples:

```text
github.sync.requested.v1
channel_digest.schedule.occurrence_requested.v1
```

Scheduler does not import domain repositories or decide domain behavior. What happens to due times that passed is explicit for each command type ([schedule-registration.md](specs/schedule-registration.md)).

## 11. Event architecture

### 11.1. Commands emitted

Representative commands:

```text
content.capture.requested.v1
github.repository.add_requested.v1
vault.target.reconcile_requested.v1
x.bookmarks.snapshot_requested.v1
chatgpt.export.import_requested.v1
claude.export.import_requested.v1
```

### 11.2. Events consumed

Representative events:

```text
platform.operation.reported.v1
content.document.extracted.v1
knowledge.analysis.completed.v1
github.repository.added.v1
vault.snapshot.verified.v1
social.source.upserted.v1
chatgpt.export.ingested.v1
claude.export.ingested.v1
```

Domain services produce `platform.operation.reported.v1`; Platform consumes those reports and
produces full `OperationSnapshot` values for clients. Platform consumes only the fields required to
maintain public projections. It does not duplicate complete domain records.

A report is applied only when the operation it names belongs to the report's tenant and the
service the operation was dispatched to is the one reporting. `operations.operations.reporter`
records that service when the operation is accepted: the extractor for a URL capture, a blob capture
and the webhook content-capture target, `ratatoskr-x`, `ratatoskr-instagram` or `ratatoskr-threads`
for a social capture of that provider, `ratatoskr-channel-digests` for the channel-digest routes,
`ratatoskr-sites` for a site release build (`sites.release.build`), and the schedule's
`service_name` for a scheduled occurrence. `platform_operations::accept` refuses a
reporter that is not in the kind's row of the table in `crates/operations/src/authority.rs`. The
projection loads the operation first, then requires the envelope `tenant_id` to equal `user:<owner>`
and, for a kind with a listed row, the envelope `producer` to equal the recorded reporter; an
operation of such a kind that recorded none accepts no producer. One second producer is allowed:
`ratatoskr-knowledge` ends the analysis of a capture, whether the extractor or a social service
saved its content, so its report is applied to that kind and to nothing else. `ai_archive.import` keeps its
provider-bound subject and producer check; its reporter says only who runs the import. The ChatGPT and Claude services
publish their reports with no envelope `tenant_id`, so for `ai_archive.import` the tenant may be
absent when Platform's own acceptance record for the operation names the owner; a tenant that is
present is always checked, and an import with no usable acceptance record needs the tenant like any
other kind. A kind that is not in the table allows no producer, so a new operation kind fails closed
until a row names who may report for it. A rejected report is recorded in the inbox, leaves the
status unchanged and logs only the operation id and a class.

What remains: `evt.platform.operation.reported.v1` is still one shared subject trusted by the
envelope `producer` field, so a compromised producer can forge a report for another operation of its
OWN lane, inside the tenant boundary above, and nothing more (the lane of Knowledge is a capture of
the extractor); it can no longer report for another
lane's operation. `ratatoskr_x_extractor_reports` still lets the X identity read every tenant's
operation-report metadata. Per-producer report subjects would close both and need a contract change.

The Platform-owned `platform.operation.progressed.v1` contract carries a full snapshot, but
publishing that event is not implemented. Clients currently receive snapshots through REST and SSE.

## 12. Capability architecture

The capabilities endpoint decouples clients from deployment composition.

```json
{
  "api_version": "1.0",
  "minimum_client_versions": {
    "web": "1.0",
    "mobile": "1.0"
  },
  "capabilities": [
    "content.submit",
    "github.catalog",
    "vault.snapshots",
    "social.x",
    "archive.chatgpt",
    "telegram.mini_app"
  ]
}
```

Capabilities reflect enabled, healthy, and authorized features. They do not reveal internal service topology or secrets.

`library.search` and `library.read_state` additionally require the last background Knowledge
observation to be healthy. A successful observation must name service `knowledge` and declare both
library capabilities; partial or unrelated documents fail closed. Public requests never probe
Knowledge to decide capability availability. `library.ask` follows the same observation, and appears only
while Knowledge declares it, because questions need a model and can be off.
`notes.vaults` requires a reachable database and a configured notes route. The notes service serves
no capability document, so the name follows the route. `sites.manage` follows the sites route by
the same rule, and `sessions.passkeys` follows the configured relying party id (ADR-0019).
`social_exports.instagram` and `social_exports.threads` require staging, a healthy last probe of the
service that names `social_export.receipt`, and a running consumer of operation reports.
`ai_archives.chatgpt` and `ai_archives.claude` require the same for the importer that names the archive receipt, and
a caller that may upload: a browser session or an export agent.
`channel_digests.manage` requires a bus and a digest service that answered its last background probe as ready.
`feeds.manage` requires a bus and a feed reader of the extractor that answered its last background probe.
The corresponding routes derive tenant `user:<internal-user-uuid>` from the authenticated principal,
delegate only to fixed loopback paths, and return bounded public projections with `Cache-Control:
no-store`. Search ranking and read-state persistence remain owned by Knowledge. The fleet-visible
contract is `docs/specs/library-search-read-state.md` of `ratatoskr-workspace`.

## 13. Persistence

Platform uses SQLx and explicit queries. Transactions group:

- operation creation;
- idempotency reservation;
- audit metadata;
- outbox insert.

This repository owns `schema.sql`, and `ratatoskr-edge` applies it at startup to a database that does not have it yet. A schema change edits the file in place, and a destructive change reaches an existing database only when that database is recreated (ADR-0004).

No database transaction spans a network call.

## 14. Reliability and failure handling

- Edge applies request, body, concurrency, and per-actor limits.
- Commands are published from a durable outbox.
- Domain unavailability leaves the operation queued or failed with a truthful retry state.
- Consumer restarts replay events idempotently.
- Stale running operations are reconciled by an explicit reaper: a bounded pass inside `ratatoskr-edge` (ADR-0014), not a bus round trip — every schedule occurrence creates a user-owned operation, and reconciliation is platform-internal maintenance with no principal to own one.
- Scheduler occurrences use deterministic IDs to prevent duplicate work.
- SSE disconnects do not affect operation execution.
- Partial domain outcomes map to `partially_succeeded`, not false success or rollback of already completed external actions.

## 15. Security boundaries

- Provider tokens are never stored or logged by Platform.
- Public payloads are size-limited and schema-validated.
- URLs and files are routed to owning services; Edge does not render or inspect active content.
- Service identities have least-privilege NATS subjects and database roles.
- Audit records capture actor, action, target, and result without copying sensitive content.
- Refresh tokens and device secrets are encrypted and rotatable.
- Session cookies use secure, HTTP-only, same-site settings appropriate to deployment.
- Internal headers are not trusted from public ingress.
- Public error responses exclude stack traces and internal subject names.

## 16. Observability

Required telemetry:

- request count, latency, status, and route template;
- authentication and authorization outcomes without sensitive identifiers;
- operation age and transition counts;
- outbox and inbox lag;
- command publication failures;
- SSE connection count and delivery lag;
- scheduler drift and duplicate suppression;
- idempotency hits and conflicts;
- dependency health and capability state.

Trace context propagates through commands and events via correlation and causation IDs.

## 17. Testing architecture

### Unit

- authorization policies;
- operation state transitions;
- idempotency fingerprints;
- capability calculation;
- scheduler occurrence IDs;
- error mapping.

### Integration

- PostgreSQL transactions and the schema;
- outbox publisher and inbox deduplication;
- NATS command/event flow;
- session rotation and revocation;
- SSE replay and reconnect;
- provider callback relay using fake owning services.

### Contract

- public OpenAPI compatibility;
- event/command fixtures from `ratatoskr-contracts`;
- generated client compilation;
- old/new operation projection compatibility.

### End-to-end in workspace

- submit article and observe completion;
- add GitHub repository with partial-success result;
- upload an AI export through a registered device;
- authenticate a Telegram Mini App session;
- disable a service and verify capability/progress behavior.

## 18. Deployment architecture

The three binaries use separate runtime roles and least-privilege credentials even when built from one repository.

```text
edge:
  public network
  owns identity + operations + platform_ingest, and applies schema.sql
  the one NATS identity: publish cmd.>, JetStream API, consume through its own inbox

ingest:
  selected inbound adapters, on a public listener of its own
  platform_ingest + operations tables it writes; NO access to identity
  writes commands to operations.outbox; no NATS credential

scheduler:
  no public listener except health
  operations tables it writes; NO access to identity or platform_ingest
  writes commands to operations.outbox; no NATS credential
```

The two roles that publish no NATS message hold no NATS credential, and this differs from what this
section said before milestone 9. It promised "limited" and "allowlisted" command publish permissions
for them, which could not have been built: both write into the SHARED `operations.outbox`, and the
pump that drains it cannot be told which role wrote a row, so a per-role subject allowlist on the
broker would have constrained the relay rather than the writer. What constrains them instead is the
per-role PostgreSQL grants of `deploy/postgres/02-grants.sql` and the subject CHECK on the outbox
itself. [ADR-0013](adr/0013-single-host-deployment-profile.md) records the trade.

Exactly one Edge process runs, and its state is entirely in PostgreSQL and the event bus. Scheduler uses leases or advisory locks so that a restart overlapping a drain, or a bus redelivery, cannot emit an occurrence twice — not because there is a second instance. The deployment target is a single host (`ratatoskr-workspace/docs/DEPLOYMENT_TARGET.md`); ADR-0010 records why every lock, lease and deduplication control is retained there, and forbids removing them on the grounds that one instance makes them unnecessary.

## 19. Architectural invariants

1. Public clients communicate only with Edge.
2. Durable acceptance precedes `202 Accepted`.
3. Long-running work is represented by operations.
4. Platform owns identity and public operation state, not domain records.
5. Provider credentials remain in provider services.
6. Cross-schema writes and shared ORM entities are prohibited.
7. Delivery is at-least-once; handlers are idempotent.
8. Scheduler publishes commands and contains no domain workflow.
9. Ingest normalizes and routes but does not extract or analyze.
10. Terminal operation states do not regress.
11. External writes require owning-service consent and audit semantics.
12. Capabilities describe supported public behavior, not internal topology.

## 20. Evolution

Initial milestones, as sketched during design. **`docs/IMPLEMENTATION_PLAN.md` is the plan of
record** and this list is not maintained against it: the two decompose the same work differently and
number it differently, so quoting a milestone number from here is how two plans of record come to
disagree. Kept because the ordering below still reads as the intended arc.

1. Identity, session, operation, idempotency, and error foundations.
2. Transactional outbox/inbox and NATS integration.
3. `POST /v1/captures`, operation polling, and SSE.
4. Capabilities endpoint and generated public client.
5. GitHub and Extractor command vertical slices.
6. Registered-device auth for mobile, extension, and export agent.
7. Telegram Mini App assertion exchange.
8. Scheduler and generic webhook ingress.
9. Thin Scheduler command publication and the single-host deployment profile (ADR-0013).
10. The `linux/arm64` artifact and the first end-to-end slice on the deployment target.

Projection hardening was listed at 9 and is in no item; it is unassigned rather than scheduled. Stale-operation reconciliation left that sentence at ADR-0014, which accepts it as a reaper pass inside `ratatoskr-edge`.

Material changes to identity ownership, public API versioning, or operation semantics require ADRs and coordinated contract updates.
