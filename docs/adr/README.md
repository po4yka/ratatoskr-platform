# Platform ADRs

Use `NNNN-short-title.md` with status, context, drivers, options, decision, consequences, security/privacy, compatibility/migration, validation, and follow-up.

The numbers below are the FILES, not a plan. Milestone 1 wrote a backlog here that reserved numbers
for titles it guessed at, and later milestones spent three of those numbers on other decisions — 0004
on migrations, 0005 on NATS subjects, 0006 on `OpenAPI`. A reserved number is a promise about work
nobody has done yet, so this list no longer makes them: an ADR gets the next free number in the pull
request that writes it.

- ADR-0001: unused. Milestone 1 reserved it for "public authentication and device credential model"
  and never wrote it; the number is left empty rather than reused, because a dangling reference to
  ADR-0001 in an old review comment must not resolve to something else.
- [ADR-0002](0002-operation-state-machine-and-progress-semantics.md): Operation state machine and
  progress semantics. **Accepted.** Open question Q3 is answered by workspace change
  [`unblock-the-first-domain-service`](https://github.com/po4yka/ratatoskr-workspace/tree/238d0f1/openspec/changes/archive/2026-08-21-unblock-the-first-domain-service):
  producers report progress to Platform, and Platform owns the snapshot contract.
- [ADR-0003](0003-service-identity-and-producer-name.md): Service identity and the wire producer
  name. **Accepted.**
- [ADR-0004](0004-migration-layout-and-query-checking.md): Schema layout and query checking. Its migration-layout half is amended: there is one `schema.sql` and no ledger.
  **Accepted.**
- [ADR-0005](0005-nats-subjects-and-delivery.md): NATS subjects and delivery. **Accepted.**
- [ADR-0006](0006-public-api-versioning-and-openapi.md): REST versioning, and who owns the public
  `OpenAPI` document. **Accepted**, and discharged at milestone 7: the document is generated.
- [ADR-0007](0007-correlation-identity-and-trace-context.md): Correlation identity and trace context.
  **Accepted.**
- [ADR-0008](0008-capability-discovery.md): What a capability is, and what it is computed from.
  **Accepted.**
- [ADR-0009](0009-one-spelling-for-generic-ingest.md): One spelling for generic ingest. **Accepted**,
  and closes open question Q2.
- [ADR-0010](0010-single-node-deployment.md): One process per role, and why the locks stay.
  **Accepted.**
- [ADR-0011](0011-identity-assertion-trust-model.md): What an identity assertion is, and what
  Platform must hold to believe one. **Accepted.**
- [ADR-0012](0012-oauth-callback-relay.md): How an authorization code reaches the service that owns
  it. **Withdrawn**: no service used the relay, so Platform has no OAuth callback any more.
- [ADR-0013](0013-single-host-deployment-profile.md): The single-host deployment profile — where
  schedules live, which process publishes, the NATS credential, the three database roles, and what
  the units enforce. **Accepted**, and discharges what ADR-0005 reserved and ADR-0010 scoped out.
- [ADR-0014](0014-stale-operation-reconciliation.md): Stale-operation reconciliation — why the
  reaper is an edge task and not a scheduler command, what counts as liveness, and how an operation
  nobody advances reaches a truthful end. **Accepted**, and discharges what S14 required and
  ADR-0002 left unassigned.
- [ADR-0015](0015-edge-routing-model.md): Edge routing to domain services — path-prefix reverse
  proxy at edge, minted identity claims instead of per-service credentials, streaming pass-through,
  route-class budgets, envelope normalization, truthful upstream failures, and why client uploads
  traverse edge to per-service blob receipts. **Accepted**; `docs/specs/edge-gateway.md` describes the
  gateway as it behaves today.
- [ADR-0016](0016-device-credential-model.md): Device credential model — primary-session pairing,
  device-root and rotating session credentials, lifecycle visibility, revocation, and pairing abuse
  limits. **Accepted**, and closes the authentication half milestone 8 left open.
- [ADR-0017](0017-public-route-class.md): The `public` route class and the site route classes — an
  anonymous, cacheable class for the Content Delivery API of `ratatoskr-sites`, rate-limited at
  Edge before the proxy, and one class (`management`, `site-origin`, `sign-in`, `release`) for every
  route under `/v1/sites/{site}/`, without which Edge refuses to start. **Accepted** (SITE-025).
- [ADR-0018](0018-browser-session.md): The browser session and its sign-in code — a one-time code
  from the bot, a credential that lives only in a `__Host-` cookie, and the check against forged
  requests. **Accepted.**
- [ADR-0019](0019-passkeys.md): Passkeys, and the crate that checks them — the everyday sign-in of
  the web client, with `webauthn-rs`, its MPL-2.0 licence exception, and why no OpenSSL enters.
  **Accepted.**
- [ADR-0020](0020-feed-reading.md): Edge reads feeds through the extractor — why the loop is not in
  Ingest or in the Scheduler, and why Platform gets no way to the internet. **Accepted.**

Still unwritten, and deliberately unnumbered until somebody writes one: idempotency retention, which
should be written in the same pull request as the retention loop rather than left here.
