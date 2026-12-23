# Library API

Edge serves library search and the read state to a signed-in user. Knowledge owns the data, and Edge calls it
through a dedicated loopback client. The rules for both sides are `docs/specs/library-search-read-state.md` of
`ratatoskr-workspace`.

## Search

`GET /v1/library/search` needs a session. The router and the OpenAPI document come from the same route table, so
they show the same parameters, response type and errors.

| Parameter | Rule |
|---|---|
| `q` | Optional, at most 512 Unicode scalar values. |
| `read_state` | Optional, `read` or `unread`. |
| `limit` | 1 to 100, default 25. |
| `offset` | Not negative, default 0. |

- An unknown parameter, a tenant selector included, and a value outside its rule are `400`
  (`platform.request.invalid`). Edge does not call Knowledge for them.
- The answer holds `items`, `limit`, `offset` and `has_more`, with `Cache-Control: no-store`.
- An item holds `analysis_id`, `document_id`, `title` (at most 256 Unicode scalar values), an optional `snippet`
  (at most 512), an optional `score` that is finite and positive, and `read_state`. A missing optional field
  stays absent.
- Edge never exposes tenant references, owner-context strings, table identifiers, provider errors or internal
  routes.

## Read state

`PUT /v1/library/items/{analysis_id}/read-state` needs a session.

- The JSON body holds exactly one member, `read_state`. The answer returns the state that Knowledge stored.
- Repeating the same replacement is safe and changes no favorite or other user content.
- The analysis of another user and a missing id get the same `404`.

## Tenant

- Edge derives the tenant from the authenticated principal and sends it only through its own client. Identity and
  reserved headers of the caller never influence it.
- A page holds only results of the authenticated user.

## Calling Knowledge

- The client has a connect deadline, a response-header deadline, a total deadline and a bound on the response
  size.

| Knowledge | Answer of Edge |
|---|---|
| Connection failure | `503` (`edge.upstream_unavailable`), retryable |
| No complete answer in time | `504` (`edge.upstream_timeout`), retryable |
| Any other failure status, an oversize body, or a success body outside the contract, such as an unknown state or a score that is not finite | `502` (`edge.upstream_invalid_response`) |

- The raw body and the topology of the upstream reach neither the client nor an ordinary log. The log holds only a
  class of failure.

## Capabilities

`library.search` and `library.read_state` belong to the closed capability vocabulary. Each appears only when Edge
serves its route, the session and database path is available, and the last background observation of Knowledge was
healthy. When that observation turns unhealthy, both names leave the next answer and their gauges report zero. A
public request never makes the observation.
