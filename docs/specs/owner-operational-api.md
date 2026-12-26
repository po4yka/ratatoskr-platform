# Owner operational API

The `/v1/admin/*` routes, through which the Platform owner inspects operations, schedules, the audit trail and the
cost of the models.
The contract is `docs/specs/operational-inspection-api.md` of `ratatoskr-workspace`.

## Authorization

- Every request checks the live `platform.owner` grant. No session caches it, and what a client shows or hides
  does not matter.
- A user without the grant gets `403` and no row. A revoked grant takes effect on the next request, while the
  session itself stays valid.
- When the grant cannot be read, the answer is a dependency failure (`504`). The caller counts as neither allowed
  nor denied.
- `GET /v1/capabilities` lists `platform.audit.inspect`, `platform.operations.inspect` and
  `platform.schedules.inspect`, in sorted order, only to a live owner and only while the database is ready. A
  member and a revoked owner see none of them. `platform.model_usage.inspect` follows the same rule and also needs a
  Knowledge that answered its last background observation.

## Common rules

A page of the lists has 20 rows by default and at most 100. Each list has a deterministic order and a cursor, so a walk
neither repeats nor misses a row.

## Operations

- `GET /v1/admin/operations` lists operation summaries of all users, newest first.
  `GET /v1/admin/operations/{operation_id}` returns one in detail.
- The filters `state`, `kind` and `owner_user_id` match exactly, on the server.
- A summary holds only the contracted identity, lifecycle, timestamps and safe failure code. It never holds the
  private diagnostic of a failure.
- A member who reads another user's operation learns nothing, on the ordinary route or here.

## Schedules

- `GET /v1/admin/schedules` pages through `operations.schedule_status`. It never returns a command payload, a
  credential, an address or provider configuration.
- An enabled schedule that never ran shows its next due time and no last outcome. A disabled schedule stays
  listed with `enabled` false and its last recorded outcome.

## Audit events

- `GET /v1/admin/audit-events` lists audit rows newest first, with the event id as the tie-breaker, so two events
  with the same timestamp are neither repeated nor lost.
- A row holds only the contracted attribution, action, target, outcome and correlation.
- An event of the system has no actor, and both attribution fields are absent.

## The cost of the models

- `GET /v1/admin/model-usage` returns what the paid models of the whole installation cost. Knowledge keeps the ledger
  and its `docs/specs/model-usage.md` defines every number. Edge asks for `GET /internal/model-usage` on the listener of
  the gateway route `knowledge` and names no tenant.
- Knowledge does not know who the owner is, so the check of the grant here is the only one. It comes before the request
  to Knowledge.
- `days`, 1 to 92 and 31 by default, is the number of days in UTC in the daily series. Another value or another
  parameter is `400`.
- Edge forwards only the members that it knows. The names of a limit and of a purpose are open words, so a later
  Knowledge can add one.
- `limits` is empty when no paid model is configured.
- A Knowledge that cannot read its ledger or does not answer is `503`, never an empty report. One without the route is
  `502`.
- The answer carries `Cache-Control: no-store`.

Tests: `crates/public-api/tests/admin_model_usage.rs`, `crates/public-api/tests/admin_authorization_matrix.rs`.
