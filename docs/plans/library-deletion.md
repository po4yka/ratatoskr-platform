# Delete an item of the library, bring it back, analyse it again

Goal: a user can delete an item, bring a source back and ask for a new analysis. Knowledge and the Extractor have the
routes already. Platform owns the operations and repeats what did not finish.

## Decisions

- `operations.library_deletions` has one row for each deletion: owner, family and id of the source, time, step. Rows
  stay for good and hold no content, so a restored service gets every deletion again. It has no foreign key, because a
  restored Platform can lack the operation.
- One loop in Edge works the rows off: first Knowledge, then for an article the Extractor. New rows go before reopened
  ones. Each row has its own wait, and nothing ends it but success. The reaper leaves such an operation alone.
- When the item is out of Knowledge, the capture operations that led to it are marked with `item_removed_at` and give
  their keys back, so that the same link is new work.
- `DELETE /v1/library/captures/{operation_id}` is the route for an item without an analysis: the operation names the
  document or the post.
- An automatic capture of a feed asks the Extractor whether the address was removed. It waits while a deletion of the
  user is open, at most one hour, and for a reopened one until its first try.
- A repeat is an operation of Knowledge. When one is open already, the caller gets that one.
- "Bring back" calls Knowledge and then the owner service. `social` and the archives have several, and the source id
  belongs to one of them.
- The bot reads `GET /v1/library/removals` with a cursor. No new event.

## Steps

1. The whole schema with its test. 2. The rows and the loop. 3. The routes. 4. The feeds. 5. The specs, OpenAPI.

Check: the tests of `operations`, `feeds` and `public-api`, then the full gate.
