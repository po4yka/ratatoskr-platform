# Library API

Edge serves library search, one analysis with its document, and the read state to a signed-in user. Knowledge owns the data, and Edge calls it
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

## Analysis

`GET /v1/library/items/{analysis_id}` needs a session and takes no parameter.

- `analysis_id` is the id of a search item.
- The answer holds `analysis_id`, `family`, `contract_version`, `provider`, `model`, `document_id`, `title` (string or
  null), `analyzed_at`, `result` and `citations`. `family` and `contract_version` select the shape of `result`.
- `source_url` is the address of the source. Edge passes it only when it is an `http` or `https` address, and leaves the
  member out otherwise.
- A citation is `{path, block_id}`: a JSON Pointer into `result` and a block of the document.
- Edge leaves out the owner context and the versions of the prompt and of the context builder.

## Document

`GET /v1/library/items/{analysis_id}/document` needs a session. Its only parameter is `offset`, default 0.

- The answer is one page of the exact text that the analysis was made from: `analysis_id`, `document_id`, `title`,
  `language` (both can be null), `blocks` and `next_offset`. `next_offset` is null on the last page.
- A block holds `block_id`, `kind`, `in_context`, `continues` and the fields of its kind. Edge passes every field as
  Knowledge sent it, also for a kind that it does not know. A long block comes as several entries with one `block_id`:
  a client joins their `text`, `items` or `rows` while `continues` is true. The kinds, the parts of a long block and the page size are in
  `docs/specs/analysis-read.md` of `ratatoskr-knowledge`.
- The text comes from the source. A client escapes all of it, the Markdown and the `language` of a code block included.

Both answers have `Cache-Control: no-store`. An id that is not a UUID, an unknown parameter and a wrong offset are `400`
(`platform.request.invalid`), and Edge does not call Knowledge. The analysis of another user and a missing id get the same
`404` (`platform.resource.not_found`).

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
healthy. The analysis and document routes have no name of their own: they need the same Knowledge as `library.search`,
so a client offers them together with it. When that observation turns unhealthy, both names leave the next answer and their gauges report zero. A
public request never makes the observation.
