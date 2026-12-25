# Public status API

`GET /v1/status` tells anyone whether Ratatoskr works, without revealing how it is deployed. The contract is
`docs/specs/public-status-api.md` of `ratatoskr-workspace`.

- The answer is `200` with the same shape and facts whether the credential is missing, invalid or valid, an
  owner's included. The route neither creates nor needs a session.
- It lists four component groups in a fixed order: API, storage, command delivery and connected services.
- A component holds only its contracted id, state, observation time and stale flag. The route never reveals
  internal service names, addresses, versions, identifiers, readiness reasons, capability documents, diagnostics,
  user or operation data, or credentials.
- It reads only cached runtime and gateway observations. It never probes a dependency, so it answers at once while
  one is unreachable.
- Every answer carries `Cache-Control: no-store`.

## States

| Observation | Component | Overall status |
|---|---|---|
| Storage cannot serve work | storage is unavailable | unavailable |
| Command delivery cannot serve work | command delivery is unavailable | degraded |
| A connected service answered before and its last refresh failed | connected services are degraded and stale, and keep the observation time | degraded |
| A configured component never answered | unknown, without an observation time | degraded |
| Every component is operational and none is stale | operational | operational |

A stale or unknown fact is never reported as operational. The observation time of the connected services is the
oldest one among them.

## An answer of a service

About every 15 seconds Edge asks each routed service for its capability document (`capabilities_path`).

- An answer is a complete HTTP response with a status below `500` within 5 seconds, a `404` too. Most services serve
  no capability document and still answer.
- No connection, a time limit that passed, a response that breaks off, a body above 65536 bytes and every `5xx` are
  not an answer.
- What the service says does not count here. The sections of `GET /v1/capabilities` need the
  [document](edge-gateway.md#capabilities-and-readiness), so a service without one has a stale section and is
  operational here.
- A routed service that does not run makes the whole status `degraded`.

Tests: `crates/public-api/tests/status.rs`, `crates/public-api/tests/status_answers.rs`.
