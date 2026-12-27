# Library API

Edge serves library search, one analysis with its document, the read state, the tags and the collections to a
signed-in user. Knowledge owns the data, and Edge calls it through a dedicated loopback client. The rules for both sides are `docs/specs/library-search-read-state.md` of
`ratatoskr-workspace`.

## Search

`GET /v1/library/search` needs a session. The router and the OpenAPI document come from the same route table, so
they show the same parameters, response type and errors.

| Parameter | Rule |
|---|---|
| `q` | Optional, at most 512 Unicode scalar values. |
| `read_state` | Optional, `read` or `unread`. |
| `tag_id` | Optional, a UUID. Only items with this tag. An unknown tag, also one of another user, gives an empty page. |
| `limit` | 1 to 100, default 25. |
| `offset` | Not negative, default 0. |

- An unknown parameter, a tenant selector included, and a value outside its rule are `400`
  (`platform.request.invalid`). Edge does not call Knowledge for them.
- The answer holds `items`, `limit`, `offset` and `has_more`, with `Cache-Control: no-store`.
- An item holds `analysis_id`, `document_id`, `title` (at most 256 Unicode scalar values), an optional `snippet`
  (at most 512), an optional `score` that is finite and positive, and `read_state`. A missing optional field
  stays absent.
- A `snippet` marks each matched word with `<b>` and `</b>`. Everything else in it is plain text of the source, and a
  client escapes it. The source can contain the same marks. A snippet that was cut at 512 can end without the closing
  mark or inside a mark.
- Edge never exposes tenant references, owner-context strings, table identifiers, provider errors or internal
  routes.

## Analysis

`GET /v1/library/items/{analysis_id}` needs a session and takes no parameter.

- `analysis_id` is the id of a search item.
- The answer holds `analysis_id`, `family`, `contract_version`, `provider`, `model`, `document_id`, `title` (string or
  null), `analyzed_at`, `result`, `citations`, `tags`, `read_state` and `favorite`. `family` and `contract_version`
  select the shape of `result`.
- `source_url` is the address of the source. Edge passes it only when it is an `http` or `https` address, and leaves the
  member out otherwise.
- The shapes of `result` belong to `ratatoskr-knowledge`: the table in its `docs/specs/analysis-read.md` names each
  `contract_version`. The OpenAPI document lists their fields. A client escapes every text of a result.
- `tags` is a list of `{tag_id, name}` by name. `tags`, `read_state` and `favorite` are what the caller set on this
  analysis.
- `newer_analysis_id` is there when the library shows another analysis for the source now.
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

## The analysis of a source

`GET /v1/library/sources/{family}/{source_id}/analysis` needs a session and takes no parameter. It leads from a record of
a source service to the analysis that search shows for it now.

| `family` | `source_id`, a UUID |
|---|---|
| `repository` | `repository_id` of the Catalog, not the numeric id of GitHub |
| `social` | `social_source_id` |
| `ai_archive_conversation` | `ai_conversation_id` |
| `ai_archive_project` | `ai_project_id` |
| `note` | `file_id` |

- The answer holds `analysis_id`, `title` (string or null) and `analyzed_at`, with `Cache-Control: no-store`.
- While a newer version of the source is analysed, the answer is the older analysis and does not say so.
- An article has no identity here, because another text of a page is another document. Its family, an unknown one, an id
  that is not a UUID and a parameter are `400` (`platform.request.invalid`), and Edge does not call Knowledge.
- A source without an analysis, one whose analysis waits for a budget or an operator, one of another user and a missing
  one get the same `404` (`platform.resource.not_found`).
- A source that the caller deleted gets `404` with `platform.library.source_removed`.

The deletion of an item, a new analysis and the return of a source are in [library-deletion.md](library-deletion.md).

## Read state

`PUT /v1/library/items/{analysis_id}/read-state` needs a session.

- The JSON body holds exactly one member, `read_state`. The answer returns the state that Knowledge stored.
- Repeating the same replacement is safe and changes no favorite or other user content.
- The analysis of another user and a missing id get the same `404`.

## Favorite

`PUT /v1/library/items/{analysis_id}/favorite` needs a session.

- The JSON body holds exactly one member, `favorite`, a boolean. The answer returns the flag that Knowledge stored.
- Repeating the same replacement is safe and changes no read state or other user content.
- The analysis of another user and a missing id get the same `404`.

## Tags and collections

Every route needs a session, and every answer has `Cache-Control: no-store`.

| Route | Effect | Success |
|---|---|---|
| `GET /v1/library/tags` | the tags by name, with `item_count` | `200` |
| `POST /v1/library/tags` | a new tag from `{name}` | `201` `{tag_id, name}` |
| `PATCH /v1/library/tags/{tag_id}` | the new `{name}` of the tag | `204` |
| `DELETE /v1/library/tags/{tag_id}` | deletes the tag and takes it from every analysis | `204` |
| `PUT`, `DELETE /v1/library/items/{analysis_id}/tags/{tag_id}` | gives the tag to an analysis, or takes it | `204` |
| `GET /v1/library/collections` | the collections, the last changed first, with `item_count` and `updated_at` | `200` |
| `POST /v1/library/collections` | a new collection from `{name}` | `201` `{collection_id, name}` |
| `GET /v1/library/collections/{collection_id}` | the `name` and the `item_count` of the collection, and its items by position | `200` |
| `PATCH /v1/library/collections/{collection_id}` | the new `{name}` of the collection | `204` |
| `DELETE /v1/library/collections/{collection_id}` | deletes the collection and its list of items | `204` |
| `PUT`, `DELETE /v1/library/collections/{collection_id}/items/{analysis_id}` | places an analysis in the collection, or takes it out | `204` |

- No route of this table deletes or changes an analysis.
- A list takes `limit` (1 to 100, default 25) and `offset`, and answers `items`, `limit`, `offset` and `has_more`.
- A name is trimmed. A tag has 1 to 128 characters, a collection 1 to 256, and U+0000 is not valid. A name is unique for
  the caller without regard to case. A used name is `409 platform.library.name_taken`, and nothing is merged. So a
  repeated creation makes no second object, and needs no idempotency key.
- An analysis has at most 100 tags. One more is `409 platform.library.tag_limit_reached`.
- `PUT` of an item takes `{}` or `{"position": n}`, counted from 0. With a position the item is added there, or moved
  there when it is in the collection. Without one, a new item goes to the end and an old one stays. A position after the
  end is `400`. The same request again changes nothing.
- An item holds `position`, `analysis_id`, `document_id`, `title` (at most 256 Unicode scalar values, or null) and
  `read_state`. `analysis_id` and `read_state` are null for an item that names a source without an analysis. No public
  route adds or removes such an item.
- A tag, a collection or an analysis of another user and a missing one get the same `404`. So does `DELETE` of a tag that
  the analysis does not have, or of an item that is not in the collection.
- An id that is not a UUID, a wrong name, an unknown member or parameter and a wrong page bound are `400`, and Edge does
  not call Knowledge.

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
healthy. The analysis, document, source, tag and collection routes have no name of their own: they need the same Knowledge as
`library.search`, so a client offers them together with it. When that observation turns unhealthy, both names leave the next answer and their gauges report zero. A
public request never makes the observation.

Tests: `crates/public-api/tests/library.rs`, `crates/public-api/tests/library_reader.rs`,
`crates/public-api/tests/library_organize.rs`.
