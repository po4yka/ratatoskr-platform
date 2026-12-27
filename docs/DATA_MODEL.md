# Platform data model

## Owned schemas

`identity.*`: users, sessions, devices, grants, revocations, assertion nonces, browser sign-in codes, passkeys (public keys only), audit context, and site approvals (`identity.site_approvals`, the only store of the approval of a site manifest, workspace spec `site-manifest`).

`operations.*`: operations, attempts, progress entries, results, safe errors, idempotency records, projections, outbox, inbox, schedules, schedule occurrences, and the items that users deleted from the library ([specs/library-deletion.md](specs/library-deletion.md)).

`platform_ingest.*`: webhook sources, and the feed subscriptions of a user with the entries that Platform saw and the automatic captures of the day ([specs/feeds.md](specs/feeds.md)).

Scheduler state contains definitions and dispatch checkpoints only, and it lives in `operations.*` rather than in a schema of its own: a schedule exists to produce an operation and an outbox row, so a fourth schema would make every scheduler transaction a cross-schema write, which the constraint below forbids ([ADR-0013](adr/0013-single-host-deployment-profile.md)). Generic ingress stores routing metadata and blob references, not domain content authority.

## Constraints

- Private root records carry owner/tenant scope.
- Session/device secrets are hashed or encrypted and never emitted in events.
- Idempotency uniqueness includes principal and operation type.
- Terminal operation transitions are immutable except approved annotation.
- Cross-schema foreign keys/writes are forbidden.
- A schema change edits `schema.sql` in place, and it ships with a test that applies the file to a fresh database.

Retention separates security audit, session expiry, operation history, uploaded staging blobs, and idempotency windows.

`ratatoskr-edge` sweeps hourly, in batches, and the split it enforces is mechanical against user-visible. The idempotency ledger goes when its own `expires_at` says so, because that expiry is a fact the writer recorded rather than a policy. An operation gives its idempotency key back in the statement that deletes its ledger row. Audit events and schedule occurrences go on configured windows (`RATATOSKR__RETENTION__*`).

The relay deletes a published outbox row after `RATATOSKR__RETENTION__OUTBOX_DAYS`, up to 100 rows after a pass. An UNDELIVERABLE row is work a client was told had been accepted and that nobody delivered, so it is kept until a person resolves it. The consumers delete an inbox row after 8 days, one day more than the streams keep a message, so that a message never comes back after its row is gone. That time has no setting. No table may refer to a row of either table.

**`operations.operations` is swept by nothing.** Operation history is what a user reads, so how long it is kept is a product decision with somebody on the other end of it, and no milestone owns that decision yet. It is named here rather than left to be discovered.

`operations.library_deletions` is swept by nothing either, on purpose: after a restore from an older dump its rows are what deletes the items again. `operations.library_returns` holds a return whose service did not answer, for a day at most.
