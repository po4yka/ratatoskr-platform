# Operations listing

`GET /v1/operations` lets an authenticated user walk their own operations. The owner's view over all users is in
[owner-operational-api.md](owner-operational-api.md).

## Scope and order

- The answer holds only operations of the caller, newest accepted first. No field reveals that another user's
  operations exist, or how many there are.
- A call without a valid session gets the standard unauthenticated refusal.

## Query parameters

| Parameter | Rule |
|---|---|
| `state` | One of `accepted`, `queued`, `running`, `succeeded`, `partially_succeeded`, `failed`, `cancelled`. |
| `kind` | An exact kind such as `content.capture.submit`: two to four segments, each a lowercase letter and then up to 31 lowercase letters, digits or `_`. |
| `limit` | 1 to 100, default 20. |
| `cursor` | The `next_cursor` of the previous page, unchanged. |

- Two filters combine with "and".
- A value outside its rule, or a cursor that Edge cannot decode, is `400` (`platform.request.invalid`) and no page
  is served. Edge never ignores a bad filter and never restarts a listing from the beginning.

## Paging

- The cursor is opaque and anchored on the acceptance time and the operation id, never on an offset. An
  operation accepted during a walk neither shifts nor repeats the older rows, and a full walk visits each
  matching operation exactly once.
- `next_cursor` is `null` on the last page.

## Rows

- A row has `operation_id`, `kind`, `status`, `stage`, `progress_percent`, `retryable`, `correlation_id`,
  `accepted_at`, `status_changed_at`, `terminated_at` and `item_removed`.
- A row never carries results, errors or warnings. `GET /v1/operations/{operation_id}` returns those.
