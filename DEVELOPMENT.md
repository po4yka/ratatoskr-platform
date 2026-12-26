# Developing Ratatoskr Platform

> Status: Every milestone is implemented.  
> Owner: `ratatoskr-platform`  
> Last reviewed: 2026-12-23

## Current stage

Every milestone of `docs/IMPLEMENTATION_PLAN.md` exists and the commands marked **real** below are
real. Milestone 10 ran the first end-to-end slice on the deployment target itself; `deploy/README.md`
is the install, and it now says what that machine actually is rather than what the profile assumed.

Present: the Cargo workspace, its pinned toolchain and its committed `Cargo.lock`; the
`ratatoskr-platform-core`, `ratatoskr-platform-telemetry` and `ratatoskr-platform-http` library
crates; the `ratatoskr-edge`, `ratatoskr-ingest` and `ratatoskr-scheduler` binaries; typed
configuration with secret-aware values; the internal error type and its public projection; the
`tracing` subscriber with optional OTLP span export; liveness, readiness, Prometheus metrics and
version on an operator listener; SIGTERM draining; and the CI gate in `.github/workflows/ci.yml`.

Present since milestone 2 and 3: the `identity` and `operations` schemas in `schema.sql`, a local
PostgreSQL in `compose.yaml`, the `ratatoskr-platform-persistence` pool and embedded schema, and the
`ratatoskr-platform-identity` and `ratatoskr-platform-operations` crates with their integration suites.

Present since milestone 9: periodic command publication. `ratatoskr-scheduler` reads
`operations.schedules`, mints a deterministic occurrence identifier for each due time, and writes
the occurrence, an operation and an outbox command in ONE transaction. It requires
`RATATOSKR__DATABASE__URL`, applies no schema, and reads no `RATATOSKR__BUS__*` variable at
all: it publishes into the outbox and `ratatoskr-edge` runs the only relay (ADR-0013). The
single-host deployment profile is in `deploy/` — three systemd units, two PostgreSQL role files,
the NATS server configuration with its least-privilege nkey identities, a logrotate file and a
scrape fragment —
and `services/edge/tests/deployment_profile.rs` compares the parts of it a binary could
contradict.

Present since milestone 8: `POST /v1/sessions/telegram`, which exchanges a `ratatoskr-telegram`
identity assertion for a session (ADR-0011 — Platform holds only the issuer's Ed25519 PUBLIC key, so
it can verify an assertion and cannot issue one); and `identity.audit_events` finally has a writer.
The OAuth callback facade of the same milestone is gone (ADR-0012).

Present since ADR-0016: device pairing and lifecycle management — an authenticated primary session
creates a ten-minute, single-use pairing code; `POST /v1/devices/pair` exchanges it for a
registered device, a device-root secret, and the first short-lived access/refresh session pair;
`POST /v1/sessions/refresh` rotates that pair and burns a replayed session family. `GET` and
owner-scoped `DELETE` routes list or revoke sessions and devices, while `POST /v1/sessions/revoke-all`
ends every session including the caller. Pairing has both the authenticated actor limit, a bounded
unauthenticated process-wide limit, and a durable five-attempt code budget; grants and handler
denials are recorded in `identity.audit_events`.

Present since ADR-0018: the browser sign-in. `POST /v1/sessions/browser/codes` gives the Telegram
service a one-time code for a linked user, and `POST /v1/sessions/browser` exchanges it for a session
that lives only in a cookie. `RATATOSKR__IDENTITY__WEB_ORIGIN` turns it on. The suites are
`browser_sessions.rs` in `crates/public-api/tests/` and `config_web_origin.rs` in `crates/core/tests/`.

Present since ADR-0019: passkeys, the everyday way to open that session. A signed-in owner adds, lists
and removes them under `/v1/passkeys`, and `POST /v1/sessions/passkey` signs in with one.
`RATATOSKR__IDENTITY__PASSKEY_RP_ID` turns them on. The suite `passkeys.rs` in
`crates/public-api/tests/` uses a software authenticator and needs no browser.

Present since the site owner session (workspace change `add-site-owner-editing-and-live`): a
one-time PKCE sign-in code and a `site_owner` session per approved site, the site event stream with
its bounds, the draft, upload, edit, conflict, library and knowledge routes of that session, and
`operations.site_edits`, from which Edge sends `edit.completed` and `edit.conflicted`. The suites are
`site_sign_in.rs` and `site_owner_session.rs` in `crates/identity/tests/`, and `site_sessions.rs`,
`sessions.rs`, `site_route_classes.rs`, `site_capabilities.rs`, `site_events.rs`, `site_routes.rs`,
`site_edits.rs` and `site_library.rs` in `crates/public-api/tests/`.

Present since milestone 7: `GET /v1/capabilities`; the `platform_ingest` schema and the generic
webhook adapter at `POST /v1/ingest/webhooks/{source_id}`, served by `ratatoskr-ingest` on a public
listener of its own; and the generated public `OpenAPI` document in `openapi/openapi.json`, written
and drift-checked by `cargo run -p openapic`. `ratatoskr-ingest` now REQUIRES
`RATATOSKR__DATABASE__URL` and a public listener, applies no schema, and refuses to start against a
database `ratatoskr-edge` has not prepared.

Present since the operational-inspection extension: anonymous `GET /v1/status` projects cached
database, bus, and gateway observations into four sanitized public groups and never probes a
dependency from the request path. The owner-only `GET /v1/admin/operations`,
`GET /v1/admin/operations/{operation_id}`, `GET /v1/admin/schedules`, and
`GET /v1/admin/audit-events` routes use bounded keyset pages and shared Contracts response types.
They re-check the live `platform.owner` grant on every request and fail closed when authorization
storage cannot answer. Provision that grant out of band with the existing identity grant mechanism;
there is no public grant or role-management route. Public status is distinct from the
operator listener's `/health/ready`: status is anonymous and sanitized, while operator health keeps
the detailed process checks on the private listener.

Present since the fleet integration fixes (XR-021). Which routes are real, and what an operator
must do for each:

- Content capture. `POST /v1/captures` and the webhook adapter emit `content.capture.requested.v1`
  as a contract `CommandEnvelope` (producer `ratatoskr-platform`, tenant `user:<id>`), not the
  legacy command document; the extractor decodes the same shape. `POST /v1/captures/blobs`
  (`submitBlobCapture`) accepts a Telegram Mini App session's reference to a PDF the Telegram
  service stored, between 1 byte and 50 MiB, and emits the same command in its blob form. Any other
  session kind, and any blob not owned by `ratatoskr-telegram`, is `403`. The blob store is
  content-addressed and shared across users, so the session kind, the owner check and the
  unguessable 256-bit digest are what stand between a caller and someone else's bytes.
- File capture. `POST /v1/captures/files` and the three routes below it take a PDF file of at most 50
  MiB in chunks from a browser or a device session, with the code of the archive transfer
  (`crates/public-api/src/uploads.rs`). They answer `503` until `RATATOSKR__CAPTURES__FILE_ROOT` names
  the blob root that the extractor reads (`docs/specs/file-capture.md`).
- AI archives. A chunk may be up to 16 MiB (`PUT .../chunks/{index}` raises axum's 2 MiB default
  for that one route; the public listener's `RATATOSKR__PUBLIC__MAX_BODY_BYTES` must still be at
  least the chunk size, and a deployment left on the compiled 1 MiB default cannot take chunks
  above 1 MiB). The archive ceiling is `RATATOSKR__ARCHIVE_STAGING__MAX_ARCHIVE_BYTES` (default
  10 GiB, rule V21); a larger declaration is `413`, and an archive is `503` when the volume does not
  hold twice its declared size and 1 GiB of reserve. Opening a session with a media type other than `application/zip` is
  `400`. Finalize forwards `POST` with `Content-Type: application/zip`, streamed from the verified
  chunks in 64 KiB frames, and removes the staging directory once the receiver has the bytes. An
  archive route is open only while the receiver's capability document says it serves
  `ai_archive.receipt` for that route, not merely while the port answers.
- Operation reports. A report that contradicts itself (`partially_succeeded` with neither a warning
  nor an error, `failed` without an error, `succeeded` with one) is rejected and recorded in the
  inbox instead of being applied; the operation stays readable at its previous status.
- Channel digests. `PUT /v1/channel-digests/subscriptions/{channel_username}` and
  `POST /v1/channel-digests/runs` accept work as operations (`channel_digest.subscription.set`,
  `channel_digest.run`) and hand it to `ratatoskr-channel-digests` as typed commands. The three
  `GET` routes read through `RATATOSKR__CHANNEL_DIGESTS__LISTENER` (loopback, port 8098) and
  `RATATOSKR__CHANNEL_DIGESTS__SERVICE_SECRET`, both or neither (rule V22). Without them the reads
  answer `503` and the commands still work.
- Feeds. `/v1/feeds` and the routes below it keep the RSS and Atom subscriptions of a user. Edge reads the
  feeds through `RATATOSKR__FEEDS__READER__LISTENER` (loopback, port 8102) and
  `RATATOSKR__FEEDS__READER__SERVICE_SECRET`, both or neither (rule V30), and captures new entries within the
  bounds of the day (`docs/specs/feeds.md`). At `RATATOSKR__FEEDS__NEWS_HOUR` it raises one notification with the
  news of the day. Without them `POST /v1/feeds` answers `503` and nothing is read.
- Schedules. The scheduler publishes `channel_digest.schedule.occurrence_requested.v1` as a contract
  envelope whose interval is the schedule's cron grid (previous grid point clamped to seven days).
  `RATATOSKR__SCHEDULING__ALLOWED_REGISTRARS` must name `ratatoskr-channel-digests`, and the
  digest worker's `RATATOSKR__SCHEDULE__OWNER_USER_ID` must be an active user in
  `identity.users`, because Platform has no system principal: a registration for any other owner is
  rejected and audited, and no schedule is stored.
- The bus. `deploy/nats/README.md` is the operator guide for the fifteen identities and the fixed
  durables Edge provisions at startup: reload NATS, restart Edge, then start the services.
- Staging hygiene. `ratatoskr-edge` runs a bounded reaper over the archive staging root every
  `RATATOSKR__ARCHIVE_STAGING__SWEEP_INTERVAL_SECONDS` (rule V23, default 300) and re-checks the root
  and the volume's free space each time, so abandoned uploads are removed and a full volume turns
  the staging readiness false. Opening an upload again after a digest mismatch, a permanent refusal
  or an expiry returns a new token. `deploy/README.md` lists what a sweep removes and the three series.
- Stream policy (XR-021 round 5). `ratatoskr_events` still drops its oldest message at seven days or
  1 GiB. Edge provisions five more durables for Knowledge's deletion acknowledgements, erases
  single stream messages at the request of ChatGPT and Claude
  (`cmd.platform.stream_erasure.requested.v1`, audited in `operations.stream_erasure_audit`), and
  exports `platform_bus_consumer_*` and `platform_bus_stream_*` series that the rules in
  `deploy/monitoring/ratatoskr-bus-alerts.rules.yml` watch.

Present since milestone 6: the outbox publisher and the operation-event consumer run inside
`ratatoskr-edge`, and `GET /v1/operations/{id}/events` streams progress as Server-Sent Events with
`Last-Event-ID` replay. The bus is required: `ratatoskr-edge` refuses to start without
`RATATOSKR__BUS__URL`, because a process without a publisher would accept captures that nobody
delivers (section NATS).

Present since milestone 5: the versioned public API — `POST /v1/captures` and
`GET /v1/operations/{id}` — session authentication, and the idempotency ledger. `ratatoskr-edge` now
REQUIRES `RATATOSKR__DATABASE__URL` and refuses to start without it: every route it serves reads or
writes the database, and a process that started anyway would report itself ready and then fail every
request.

Present since the operation-surface extension: `POST /v1/operations/{id}/cancel`, which records a
stop request on a live operation (`cancellation_requested_at`), enqueues one
`cmd.platform.operation.cancel_requested.v1` through the outbox in the same transaction, and answers
with current truth — `202` while anything can still happen, `200` with the outcome for an operation
that already finished; and `GET /v1/operations`, an owner-scoped listing with exact `state` and
`kind` filters and keyset-cursor pagination over `(accepted_at, operation_id)` whose rows carry the
lifecycle fields but not the heavy payload collections. Cancellation reaches `cancelled` only when
the owning service reports it back; a stop request is not a sign of life, and the reaper still fails
an operation that stays silent past its staleness bound.

Present since off-host recovery: the daily NVMe dump, the configuration and, on a host with Borg, its
export are encrypted with an age recipient whose identity is held off the Pi, and copied to a single
S3-compatible bucket through root-only environment files. The files of eight services follow daily in encrypted
packs (`ratatoskr-offhost-files.py`). Remote lifecycle policy is independently ninety days rather than the local fourteen dumps,
and an off-host verifier's weekly systemd timer downloads, decrypts, and restores yesterday's dump
into a disposable PostgreSQL 17 database. The verifier runs no Ratatoskr process; it exists only to
prove recovery. `deploy/backup/README.md` installs both sides and gives the replacement-board
runbook. Continuous WAL shipping remains deliberately absent: it needs a separately designed
continuous remote transport, retention, monitoring, and point-in-time recovery contract.

Present since milestone 4: the transactional outbox and the inbox in `operations`, the NATS subject
grammar, and the relay of `ratatoskr-service-runtime` that moves claimed rows onto the bus. Both routes that
accept work write their command into the outbox; the relay runs in `ratatoskr-edge` only.

Absent: nothing that a milestone owns. Stale-operation reconciliation left this list at ADR-0014: it
is the reaper pass in `ratatoskr-edge` (ADR-0014), bounded by
`RATATOSKR__OPERATIONS__STALE_AFTER_SECONDS`. Operation-history retention remains unowned and
absent. The bus alert rules exist in `deploy/monitoring/ratatoskr-bus-alerts.rules.yml`, but this
repository starts no engine that evaluates them (`deploy/README.md`, What is still missing).

## Toolchain

Rust and Tokio, Axum and Tower, figment for configuration, `tracing` with OpenTelemetry, and
Prometheus text exposition. SQLx/PostgreSQL, NATS JetStream and OpenAPI are implemented parts of the
stack. The pinned toolchain in `rust-toolchain.toml` is the only
supported one, and every command is run with `--locked` against the committed `Cargo.lock`.

## Command families

Each family below states whether its commands are runnable and the milestone that made them so. All
of them are real today. The first scaffold pull request had to document seven families before three of
them could run, and open question Q7 records how that requirement was read.

| Family | Status | Arrives |
|---|---|---|
| Rust | **real** | — |
| Test | **real** | — |
| Local run | **real** | — |
| PostgreSQL | **real** | milestone 2 |
| Schema | **real** | milestone 2 |
| NATS | **real** | milestone 4 |
| `OpenAPI` | **real** | milestone 7 |
| Artifact | **real** | — |

### Rust — also the CI gate, in this order

```bash
cargo fetch --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
git ls-files -z "*.rs" | xargs -0 -r wc -l | awk '$2 != "total" && $1 > 850 { print; bad = 1 } END { exit bad }'
cargo build --workspace --locked
cargo test --workspace --locked
cargo build --workspace --locked --release
```

The debug build is not redundant with the release build at the end, and it is not there for speed.
`services/edge/tests/boot.rs` executes `ratatoskr-ingest` and `ratatoskr-scheduler` as child
processes, and `cargo test` builds the binary of the package under test only — it never produces a
sibling package's plain binary. Skip this step and three of the four boot tests fail on any target
directory that a previous `cargo build` has not already populated, which is every clean checkout.
That is why the failure was invisible on a developer machine and immediate in CI.

This list and the step list in `.github/workflows/ci.yml` are the same list. If they drift, this
document is wrong. A step in the workflow asserts it for the `cargo` commands; the file-size line is
compared by eye.

`cargo deny check` is not in the list: it runs in its own `deny` job in the same workflow, so a new
RustSec advisory fails that job without hiding a clippy or test failure in the gate behind it. Run
it locally before a pull request all the same. It exists because nothing else in CI reads RustSec.
When it was first run against this graph it reported five advisories, four of them a rustls-webpki
reachable from `ratatoskr-edge` and one an unmaintained crate with no safe upgrade — none of which `cargo clippy` or
`cargo test` can see. `deny.toml` also pins the dependency-source policy, including
`required-git-spec = "rev"`, which turns the prose rule in `Cargo.toml` about branches and tags not
pinning into an exit code.

`cargo run -p openapic -- generate` is **not** in the gate, and must never be. It writes
`openapi/openapi.json` from the routes, so a gate that ran it before `cargo test` would regenerate
the artifact it is about to check and pass on any drift at all — the same vacuous sequence the
sibling contracts repository documents. Generating is the FIX, run by a developer who changed a
route; `cargo test` is the CHECK, and it is the only one CI runs.

`cargo fetch --locked` resolves the `ratatoskr-contracts` git dependency over `https://`, and
`ratatoskr-contracts` is a public repository, so it needs **no credential at all** — not locally and
not in CI. The workflow holds no secret, and there is no `.cargo/config.toml`: Cargo's built-in git
client reads an `https://` URL without help, which is why the `net.git-fetch-with-cli` workaround
that an `ssh://` URL required is gone.

If `ratatoskr-contracts` is ever made private, this reverses: the contracts URLs in `Cargo.toml` go back
to `ssh://git@github.com/…`, `.cargo/config.toml` returns with `net.git-fetch-with-cli = true`, and
CI needs a read-only deploy key. That is a **build** credential, not a test credential — and it is
worth not holding one until the day it protects something.

### Test

```bash
cargo test --workspace --locked
cargo test -p ratatoskr-platform-core --locked --test config_validation
```

No test opens a network socket to anything but `127.0.0.1` or reads a production credential. The
NATS permission-matrix tests start disposable local `nats:2-alpine` containers, generate their own
short-lived NKeys, and remove both container and seed-bearing fixture directory before returning.
`crates/eventing/tests/deployed_nats_config.rs` runs the real `deploy/nats/ratatoskr.conf`, rendered
by `platform-nats-profile` (the only way to start `nats-server` on it: the committed file carries
placeholder keys), one test per identity, on a container with its client port published, so the
bind address, every grant and every refusal are proven on a real broker.
Production credentials are never required for the default tests.

Configuration tests use `figment::Jail`, which gives each test an isolated environment and working
directory. They cannot use `std::env::set_var`: it is `unsafe` in edition 2024 and the workspace
inherits `unsafe_code = "forbid"`.

### Local run

```bash
# the database and the broker; edge refuses to start without either
docker compose up -d

# edge, with a public listener
RATATOSKR__DATABASE__URL=postgres://platform:platform@127.0.0.1:5432/platform \
RATATOSKR__BUS__URL=nats://127.0.0.1:4222 \
RATATOSKR__PUBLIC__BIND=127.0.0.1:8080 \
RATATOSKR__ADMIN__BIND=127.0.0.1:9464 \
RATATOSKR__TELEMETRY__LOG_FORMAT=pretty \
  cargo run --locked -p ratatoskr-edge

# scheduler; it reads its schedules from the database and refuses to start without one
RATATOSKR__DATABASE__URL=postgres://platform:platform@127.0.0.1:5432/platform \
  cargo run --locked -p ratatoskr-scheduler

# ingest needs a database and an explicitly named public bind; it carries no default for one
RATATOSKR__PUBLIC__BIND=127.0.0.1:8181 \
RATATOSKR__DATABASE__URL=postgres://platform:platform@127.0.0.1:5432/platform \
  cargo run --locked -p ratatoskr-ingest

# validate a configuration without starting anything (exit 0 or 78)
cargo run --locked -p ratatoskr-edge -- check-config

# probe it
curl -si localhost:9464/health/live
curl -si localhost:9464/health/ready
curl -s  localhost:9464/metrics | grep '^platform_'
curl -s  localhost:9464/version
curl -si localhost:8080/nope        # 404 + ErrorEnvelope + x-correlation-id
curl -si localhost:8080/health/live # 404 — probes are NOT on the public listener

# watch the drain: readiness flips to 503 while the listener still answers
kill -TERM "$(pgrep -f ratatoskr-edge)"
```

`ratatoskr-edge` and `ratatoskr-ingest` each bind a public listener; the edge default is `8080` so it
runs on a DEVELOPER machine with no configuration. `ratatoskr-ingest` has no compiled default and
refuses to start without an explicit bind: on the deployment target `8081` is already held by another
process, and a port on a host with co-tenants is an allocation, not a default. Its allocation there
is `8181` (`ratatoskr-workspace/docs/DEPLOYMENT_TARGET.md`). `ratatoskr-scheduler` never binds one
(`docs/ARCHITECTURE.md` S18) and refuses to start if one is configured.

A webhook source is registered by an operator — there is no route for it, because who may create a
source on whose behalf is the authorization work of milestone 8:

```sql
insert into platform_ingest.webhook_sources
    (source_id, owner_user_id, label, token_hash, target, created_at)
values (gen_random_uuid(), '<user>', 'an rss shim', digest('<credential>', 'sha256'),
        'content.capture', now());
```

Domain services register schedules by publishing
`cmd.platform.schedule.registration_requested.v1`. The `payload` holds `service_name`, a service-
unique `name`, `owner_user_id`, five-field UTC `cron_expression`, `command_type`,
`operation_kind`, command-payload template, and `enabled`. Edge validates the cron and the
configured service-producer allowlist, reconciles the row atomically, and records the decision in
the audit trail. There is intentionally no direct operator insert path; `deploy/README.md` explains
the interim allowlist limitation and the schedule-status query.

### PostgreSQL — real

```bash
docker compose up -d                 # PostgreSQL 17 on 127.0.0.1:5432, user/password/database `platform`
docker compose down -v               # the documented reset: drops the named volume with the data
```

The major version is pinned to what the deployment target runs, which is **17**
(`ratatoskr-workspace/docs/DEPLOYMENT_TARGET.md`). ADR-0004 chose runtime-checked queries, so this
container is the only verification the SQL gets, and against a different major it verifies the wrong
thing. Moving the pin is not a tag bump: PostgreSQL refuses to start on a data directory initialised
by another major, so `docker compose down -v` — the documented reset above — is part of the change.

Collation is stated, never inherited. `compose.yaml` and `.github/workflows/ci.yml` set the same
`POSTGRES_INITDB_ARGS`, and `TestDatabase::create` names the locale on every `create database`
instead of copying `template1`. Without that, a text index sorts one way where it is built and
another where it is read — and a `unique` index that does not hold is not a performance problem:
`identities_provider_external_id_key` not holding means one external account maps to two internal
users. ICU rather than glibc because PostgreSQL tracks the ICU version and warns on a mismatch, while
a glibc collation changes silently across a distribution upgrade.

The default `PLATFORM_TEST_DATABASE_URL` matches this compose file, so `docker compose up -d` followed
by `cargo test --workspace` needs no further setup. The integration suite creates a disposable
database per test and drops it afterwards; a test that panics deliberately leaves its database behind
so the failure can be inspected.

`ratatoskr-edge` and `ratatoskr-ingest` both require `RATATOSKR__DATABASE__URL` and refuse to start
without it. Edge owns `schema.sql` and applies it at startup; ingest applies none — S18 gives it a
least-privilege role, and a role that may create a schema is not one — so it checks that the schema is
there and says so in one sentence if it is not.

### Schema — real

```bash
# `schema.sql` is embedded in the binary by `include_str!`, so there is no separate apply step in a
# deployment: `ratatoskr-edge` applies it at startup, under a PostgreSQL advisory lock, which is
# what makes a restart overlapping the previous process's grace window safe.
# This raw form is for a database that has no schema yet. The file opens each schema with a bare
# `create schema`, so a second run of THIS command fails on the first one that already exists. That
# is not the path a service takes; see below.
docker exec -i ratatoskr-platform-postgres psql -U platform -d platform < schema.sql
```

**A schema change edits `schema.sql` in place.** There are no migrations, no migration tooling and no
`_sqlx_migrations` ledger: no database holds data that has to survive a schema change. A wrong
comment is corrected where it is wrong. `Database::apply_schema` asks whether `identity` exists
before it applies, under the lock, so calling it twice is a no-op — which is what makes every
restart after the first one work. The idempotence is that check, not a property of the file.

The other side of that check: it also means an edited `schema.sql` never reaches a database that
already has a schema. To pick up a change, drop the database and let the next start create it.

One file rather than the two directories `docs/ARCHITECTURE.md` S3 once drew, and the queries are
checked at run time rather than by the `sqlx::query!` macros. Both choices, and the reasons, are
ADR-0004.

### NATS — real

```bash
docker compose up -d                 # PostgreSQL and NATS JetStream together
# Edge declares the stream it publishes to (`cmd.>`) and the one it consumes from (`evt.>`).
# JetStream does not acknowledge a publish to a subject no stream covers, so without those streams
# every command would be tried again for ever.
docker exec ratatoskr-platform-nats wget -q -O- http://127.0.0.1:8222/healthz   # {"status":"ok"}
```

Both streams are created with **stated** limits, never `jetstream::stream::Config::default()`. Every
unset field of that struct is its zero, and under `RetentionPolicy::Limits` those zeros mean "no
limit": the stream retains everything until the store fills and then, under `DiscardPolicy::Old`,
silently deletes the oldest messages — the ones nobody has consumed. The asymmetry between the two
streams is the decision: a command stream **refuses** a publish when full, because the outbox is the
durable copy and a refusal becomes a retry with a bounded backoff that an operator can see; an event stream drops its oldest, because an event is a fact its producer already recorded.

`get_or_create_stream` does not reconcile. A stream created earlier with different limits keeps them,
and the client says nothing — so a deployment carrying corrected limits reports success and changes
nothing. `platform_eventing::stream::ensure` therefore compares and returns the differing fields, and
the services log them at WARN. Fixing one is an operator action against the broker:

```bash
docker exec ratatoskr-platform-nats nats stream rm ratatoskr_commands -f   # then restart the service
```

`PLATFORM_TEST_NATS_URL` overrides the broker the suite uses; the default matches `compose.yaml`.
JetStream is required, not optional: the publisher waits for an acknowledgement, and core NATS
acknowledges nothing.

The tests that start a broker of their own with a generated ACL (`crates/eventing/tests/deployed_nats_config.rs`,
`nats_permissions.rs`) run it as a `nats:2-alpine` container, as CI does. On a machine without a Docker daemon,
`PLATFORM_TEST_NATS_SERVER=/path/to/nats-server` (2.10 or later) runs the same configuration as a child process on a
loopback port taken from `PLATFORM_TEST_NATS_PORTS` (`first-last`, default `57623-57639`), with the JetStream store moved
into the fixture directory and the monitoring listener dropped. The ACL under test is the same file either way.

Subjects are `cmd.<type>` and `evt.<type>` where `<type>` is the contract type name (ADR-0005). The
class prefix is the privilege boundary a NATS credential is granted over.

`ratatoskr-edge` REQUIRES `RATATOSKR__BUS__URL` and refuses to start without it, exactly as it
refuses without a database. It was a warning until milestone 7's survey pointed out what that bought:
edge came up healthy, reported `content.submit` unavailable through `/v1/capabilities`, and piled
every accepted capture into `operations.outbox` with no publisher and no alert — a service that
passes its own readiness check while doing nothing.

`ratatoskr-edge` runs the only relay, and ADR-0013 decides that it stays the only one: `ratatoskr-ingest` and `ratatoskr-scheduler`
write commands into the outbox and publish none of them, so with edge down the other two accumulate
work nobody sends. That is a backlog rather than a loss — the outbox is the durable half — and
`deploy/README.md` gives the query that shows it. The consequence for the other two roles is that
they hold no NATS credential and open no connection to the broker.

### Artifact — real

```bash
# The image the deployment runs. `--platform` is not optional: the target is aarch64 and a build that
# omits it produces whatever the builder happens to be.
docker buildx build --platform linux/arm64 \
  --build-arg RATATOSKR_GIT_SHA="$(git rev-parse HEAD)" \
  -t ratatoskr-platform:dev .

# It carries three binaries and no default command, so every caller names one.
docker run --rm ratatoskr-platform:dev ratatoskr-edge check-config
```

`debian:12-slim` is the runtime stage because it IS glibc 2.36, the target's version
(`ratatoskr-workspace/docs/DEPLOYMENT_TARGET.md`) — an exact match rather than an approximation. A
binary linked against a newer glibc does not start against an older one, and the failure is a loader
error that names nothing useful.

`RATATOSKR_GIT_SHA` is read at COMPILE time through `option_env!`, so a build that omits the argument
produces binaries reporting `git_sha: unknown` through `/version` and `platform_build_info` — the
first thing anyone looks at when a deployment misbehaves. CI passes `github.sha` and asserts the
running container reports it back.

CI builds this on a NATIVE `ubuntu-24.04-arm` runner rather than under QEMU on the x86 gate. This
repository is public, so those runners cost nothing, and emulating a 368-crate Rust build is the
difference between minutes and hours. The job builds and smoke-tests the artifact rather than
re-running the suite: the suite checks behaviour and already does that; this job answers the one
question the suite cannot, which is whether the thing we ship starts on the thing we ship it to.

### `OpenAPI` — real

```bash
cargo run --locked -p openapic -- generate   # write openapi/openapi.json from the route tables
cargo run --locked -p openapic -- check      # exit 1 if it would differ
```

ADR-0006 fixes the direction: Platform generates the document FROM its routes, and
`ratatoskr-contracts` owns the payload types the routes carry — their schemas come from the same
`schemars` derives that produce contracts' published `JSON` Schema, so no type is described twice.

The document cannot drift from the router because there is one table. Each serving crate exposes a
list of `(RouteDoc, MethodRouter)` pairs; `routes()` folds the first half and `surface()` collects the
second. A documented route with no handler does not compile, and a served route with no description
cannot be added without writing one.

`cargo test --workspace` fails when `openapi/openapi.json` is stale, and its message names the command
above. Never edit the file: the routes are the source, and the next `generate` undoes a hand edit.

### `docs/ARCHITECTURE.md` S16 coverage — and the debt in it

The "Emitted" column is the point, and every `no` in it is deliberate. Emitting an absent signal as
an always-zero series would be worse than absence: a panel reading `outbox_lag: 0` and a `for: 5m`
alert that never fires both assert that a component is healthy when nothing is watching it.

`platform_telemetry::metrics::ALL` is the canonical list of instruments, and test T-4
fails if a rename or inventory change is not handled deliberately.

**This table was a plan, became a debt, and is now closed.** Milestone 1 wrote it with an "Arrives"
column, and milestones 2 through 7 then shipped the SUBJECTS — operations, an outbox, idempotency,
SSE, a capability document — without shipping the instruments that watch them. Every row was a thing
this repository did and could not see itself do. Each one now has a publication point, and
`platform_telemetry::metrics::ALL` is the whole list, pinned by test T-4: a rename breaks that test
before it breaks a dashboard.

| S16 requirement | Emitted | Where it is published |
|---|---|---|
| request count, latency, status, route template | `http_server_request_duration_seconds` and its derived `_count` | the one public-router middleware |
| dependency health | `platform_readiness` | `RuntimeState`, on every state change |
| capability state | `platform_capability_available{capability}` | the observer, from the same facts the route reports |
| authentication and authorization outcomes | `platform_auth_decisions_total{action,outcome}` | `audit::record`, so the series and `identity.audit_events` cannot disagree |
| per-actor rate-limit decisions | `platform_rate_limit_decisions_total{outcome}` | the limiter's `admit`, where each decision is made |
| operation age and transition counts | `platform_operation_transitions_total{outcome}`, `platform_operations{status}`, `platform_operations_oldest_unterminated_age_seconds` | `record_status` for the counter, the observer for the two gauges |
| what the reaper terminated | `platform_operations_reconciled_total` | the reaper's pass, beside `record_status`, so "what moved" and "what WE moved" stay separate series (ADR-0014) |
| outbox lag | `platform_outbox_pending`, `platform_outbox_oldest_pending_age_seconds`, `platform_outbox_dead_lettered` | the observer |
| command publication failures | `platform_outbox_publications_total{outcome}` | the relay, once for each attempt |
| idempotency hits and conflicts | `platform_idempotency_outcomes_total{outcome}` | `reserve`, the one statement that decides which of the three it is |
| SSE connection count and delivery lag | `platform_sse_connections`, `platform_sse_delivery_lag_seconds` | a `Drop` guard on the stream, and the frame-building loop |
| scheduler drift and duplicate suppression | `platform_scheduler_drift_seconds{schedule}`, `platform_scheduler_occurrences_total{schedule,outcome}` | the schedule pass |
| archive staging hygiene (XR-021) | `platform_archive_staging_removed_total{reason}`, `platform_archive_staging_directories`, `platform_archive_staging_oldest_directory_age_seconds` | the archive staging reaper |
| stream erasure outcomes (XR-021) | `platform_stream_erasure_total{outcome}` | the erasure consumer, per stream sequence |
| bus consumer lag and stream size (XR-021) | `platform_bus_consumer_{pending,ack_pending,redelivered,oldest_unacked_age_seconds}{stream,durable}`, `platform_bus_stream_{messages,bytes,max_bytes,oldest_message_age_seconds}{stream}` | the observer |
| reads of feeds | `platform_feed_reads_total{outcome}` | `read_due`, once the reader has answered |

Two rules held throughout, and they are the reason this was its own piece of work rather than a tail
end of some milestone that happened to notice the table.

**Where a value is published says when it is TRUE.** An event's metric is emitted where the event
happens. A property of a SET — a queue depth, an operation age, whether a capability is available —
is not knowable from any single write, so it is sampled on a timer by `ratatoskr-edge`'s observer
every fifteen seconds, which is the scrape interval. Publishing a set property from a write path
would put a full scan on a request to keep a gauge fresh between scrapes; publishing it from the
handler that happens to report it — `GET /v1/capabilities` — would produce a gauge that reports the
state of the last question rather than the state of the deployment.

**Every label comes from a closed set, and mostly by type.** `capability` is `Capability::ALL`;
`status` is the seven the CHECK constraint allows; the four `outcome` labels are enum variants. The
one that could have been a string is `AuditEvent::action`, which is now `&'static str` — a label
built from anything a request carries is a cardinality bomb, and the type is what makes that
impossible rather than a rule somebody has to remember.

## Expected workflow

- Run Edge, Ingest, and Scheduler as separate roles from one repository.
- Use typed configuration and secret-aware values.
- Keep public request handlers short; durable work becomes an operation and command.
- Write only the owned schemas `identity`, `operations` and `platform_ingest`.
- Add outbox/inbox and idempotency tests with every asynchronous path.
- Generate the public API client from OpenAPI; never hand-maintain duplicate endpoint models.

## Open questions for the repository owner

Each originally blocked a later milestone or recorded a contradiction between documents that the
milestone which found it could not resolve unilaterally. A struck-through row is answered; it is kept
rather than deleted so the answer stays attached to the question.

| # | Question | Blocks |
|---|---|---|
| ~~Q1~~ | ~~`README.md` and `docs/ARCHITECTURE.md` listed different crate sets.~~ **Closed by the implemented workspace.** S3 now records the actual crates and keeps future boundaries out of the current tree. | — |
| ~~Q2~~ | ~~**Ingress schema spelling.**~~ **Closed by [ADR-0009](docs/adr/0009-one-spelling-for-generic-ingest.md) at milestone 7.** The word is `ingest` wherever it is an identifier: the schema, the crate, the library, the binary, the S18 database role and the `/v1/ingest` path prefix. `README.md` is corrected; `AGENTS.md` turned out to use "ingress" only in prose and needed no change. | — |
| ~~Q3~~ | ~~**Event family mismatch.**~~ **Closed by workspace change [`unblock-the-first-domain-service`](https://github.com/po4yka/ratatoskr-workspace/tree/238d0f1/openspec/changes/archive/2026-08-21-unblock-the-first-domain-service).** Domain services publish `platform.operation.reported.v1`; Platform consumes those reports and owns the full-snapshot `platform.operation.progressed.v1` contract. Emitting the snapshot event is not implemented yet because no second consumer needs it; clients read the projection through REST and SSE. | — |
| ~~Q4~~ | ~~**`correlation` is not in `contracts.toml [entity_kinds].known`.**~~ **Closed by milestone 4 without widening the governed fixture vocabulary.** `EntityKind` is open on the wire, Platform keeps its event fixtures in this repository, and the published contracts deliberately keep `correlation` out of their closed fixture list. See [ADR-0007](docs/adr/0007-correlation-identity-and-trace-context.md). | — |
| Q5 | Contracts pins `serde_json = "=1.0.157"` and `schemars = "=1.2.3"` exactly. Those are graph-wide constraints: Platform cannot move past them while depending on this contracts commit, including for a security advisory. The remedy is a contracts bump, and it is worth knowing before an advisory rather than during one. | any milestone, on the day it happens |
| Q6 | `docs/ARCHITECTURE.md` S18's "no public listener except health" is read here as "the scheduler binds exactly one listener and it serves only probes", enforced by a startup validation rule. If health was meant to sit on a public listener alongside the API, the readiness body must be narrowed further, because it would then be reachable from the internet. | milestone 1, if the reading is wrong — one validation rule and one router |
| Q7 | The seven-command-families sentence is genuinely ambiguous. This document takes the documentation reading; the literal reading forces a database and a message bus into milestone 1, contradicting `docs/IMPLEMENTATION_PLAN.md` items 2 and 4. | milestone 1, if the literal reading was intended |
| Q8 | `README.md`'s former Observability metric names (`http_request_duration`, `operation_duration`, `outbox_lag`, …) carry no units and mostly have no subject. They are treated as aspirational and were replaced by the names in `platform_telemetry::metrics::ALL`, with S16 as normative. If those former names are a contract with a dashboard that already exists somewhere, that needs saying. | ongoing |
| Q9 | `missing_docs`, `unwrap_used`, `expect_used` and `panic` are all denied, inherited from contracts. That is strict for a service: every `LazyLock` constant needs an `#[allow(…, reason = "…")]`. Kept, because a control plane is exactly where an `unwrap` is a 500 — but the `reason =` discipline must hold or the allows become noise. | ongoing |
| ~~Q10~~ | ~~`ingest` and `scheduler` `main.rs` differ by one constant.~~ **Answered at milestone 7, as scheduled: they diverged.** Ingest gained a public listener, a required database, a schema check and a router; scheduler still binds nothing but its operator listener. The duplication is repaid and the two must not be collapsed. | — |

## Rules

Production code may not `unwrap`, `expect` or `panic!`, and every public item is documented; test
bodies may assert with `unwrap` and `expect`. `unsafe_code` is forbidden workspace-wide. Do not add a
crate, a directory or a configuration field for a milestone that has not started.

The size limits are in `clippy.toml`, each with the measurement behind it written beside it: 100
lines in a function, 7 arguments in a signature, 5 levels of block nesting. The fourth limit is in
`ci.yml` instead, because no Rust lint counts the lines in a file: 850 lines in a tracked `.rs` file.
Every number is the worst case this workspace already has, so the gate fails on a regression and not
on work that has not been done yet. Do not raise one to make a build pass. Take
`#[expect(clippy::too_many_lines, reason = "...")]` at the site that needs it — `expect` and not
`allow`, so the exemption reports itself as unfulfilled and is deleted once the item shrinks.

## After you clone

Turn on the pre-commit hook, which refuses a private key or a credential in a URL. Git cannot turn it on
for you, so each clone does it once:

```bash
git config core.hooksPath .githooks
```

## The Rust skills in this repository

`.agents/skills/` holds eighteen Rust skills vendored from `po4yka/rust-skills`, and
`.claude/skills/` symlinks to them. Unlike the steps above this needs nothing from your machine: the
files are in the tree, so a fresh clone already has them.

Update them with the catalogue and never by hand:

```bash
npx skills update
```

That rewrites `.agents/skills/` and `skills-lock.json` from the catalogue. Run it in one repository,
read the diff, then apply the same change to every Ratatoskr repository whose stack is Rust.
`ratatoskr-workspace/.github/workflows/drift.yml` fails when one copy differs from the others.
