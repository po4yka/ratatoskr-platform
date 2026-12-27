# Deletion from the library, repeat and return

How a user deletes an item of the library, has it analysed again and brings a source back. Platform holds no part of
an item. It keeps the request and repeats it until each service says that nothing is left. The rules of the services are
in `docs/specs/library-removal.md` of `ratatoskr-knowledge` and of `ratatoskr-extractor`, and in
`docs/specs/library-reanalysis.md` of `ratatoskr-knowledge`.

## Routes

Every route needs a session and sees only what belongs to its user. The item of another user and a missing one get the
same `404 platform.resource.not_found`. An unknown parameter and an id that is not a UUID are `400`.

| Route | Effect | Success |
|---|---|---|
| `DELETE /v1/library/items/{analysis_id}` | deletes the source of the analysis | `202` with the operation |
| `DELETE /v1/library/captures/{operation_id}` | deletes what a capture stored, also without an analysis | `202` with the operation |
| `GET /v1/library/removals` | lists the captures whose item was deleted | `200` |
| `POST /v1/library/items/{analysis_id}/reanalysis` | makes a new analysis | `202` with the operation |
| `POST /v1/library/sources/{family}/{source_id}/return` | lets a deleted source in again | `200` with `state` |

The two `DELETE` routes and the repeat need an `Idempotency-Key`, which is known for 24 hours. The same request with the
key gets the same operation, also after the item is gone.

## What a deletion takes

- It takes the source with every analysis of it, its tags, highlights, places in collections and read state. For an
  article it also takes the page or the file at the Extractor.
- What the owner service has stays: the repository, the post, the note, the conversation. So do messages that were
  forwarded, digests that were sent, and entries of a feed.
- An answer to a question that used the item is withdrawn by Knowledge.
- There is no undo and no cancel. The encrypted backups can keep the item for about 90 days.
- The operation has the kind `library.item.delete`, and an audit record of the same name. Neither holds a title or an
  address.

## A deletion by its capture

- The capture must have ended. A running one is `409 platform.library.capture_running`: the user cancels it first.
- The capture must have a result that names a document or a post. Any other capture is `404`, and so is one whose item
  was deleted already.
- `item_removed` of an operation says that its item was deleted.

## How a deletion is carried out

- The request stores a row of `operations.library_deletions` with the operation, in one transaction, and answers. The
  row names the owner, the family and the id of the source and the time of the request. It has no content.
- One loop in Edge asks Knowledge first, and for an article the Extractor next. A new request wakes it at once.
- When Knowledge answers, the item has left the library. For an article the operation is then `running` with the stage
  `erasing_files`, and it succeeds when the Extractor has erased the files. A large synchronization can hold that up
  for hours, because files are erased only while no run works.
- A step without a good answer is made again after 5 seconds. The wait doubles up to 10 minutes, and nothing else ends
  it. A deletion never fails, and [the reaper](operations-reconciliation.md) leaves its operation alone.
- What came after the request is not a part of the deletion. The services compare its time with their rows.
- A deletion of an article without a configured Extractor is `503`, and nothing is stored.

## The captures of a deleted item

- When Knowledge has deleted the item, each capture of the user from before the request that led to the source gets
  `item_removed_at` and gives its idempotency key back. The same link is then a new capture. An entry of a feed
  shows `item_removed` and no `analysis_id`.
- `GET /v1/library/removals` lists these captures in the order in which the items left, with `operation_id` and
  `removed_at`. `limit` is 1 to 100, by default 50.
- `next_cursor` is the place after the last entry, or the cursor of the request when the page is empty. A client keeps
  it and asks later for what is new. No entry comes before a cursor that was given out. The bot asks with the session of
  the user, to change its messages about the items.

## Automatic captures

- Before [an automatic capture](feeds.md#automatic-captures) Edge asks the Extractor whether the user deleted the
  address. A deleted one is `skipped`. Without an answer nothing is captured for this user in that pass.
- While the deletion of an article is open, the automatic captures of its user wait, at most **1 hour** after the
  request. They also wait when the request came after the question about the address.
- A capture by the user asks nobody. It is what brings the address back.

## A new analysis

- The operation has the kind `library.item.reanalyze`. Knowledge reports its end: the result `knowledge.analysis`, or
  one error `knowledge.reanalysis.*`. Each one is a paid call. The bot shows the end in its own message, so Platform
  raises no notification for a repeat that the bot asked for.
- One source has one open repeat. A second request gets the operation of the first.
- When Knowledge refuses or cannot be reached, no operation stays. When its answer does not come in time, the
  operation stays, because Knowledge can have taken it. The same key then asks again for the same operation.
- `GET /v1/library/items/{analysis_id}` of an older analysis has `newer_analysis_id`.

## The return of a source

- `GET /v1/library/sources/{family}/{source_id}/analysis` answers `404 platform.library.source_removed` for a source
  that the user deleted. The page of the source then offers "Bring back".
- The return tells Knowledge first and then `POST /internal/library/restatements` of the owner service, on the listener
  of its gateway route: `github`, `notes`, `x`, `instagram`, `threads`, `chatgpt` or `claude`. The body has `owner`,
  `family` and `source_id`.
- The id does not say which of X, Instagram and Threads, or of ChatGPT and Claude, has the source. So all of them
  are asked, and the one that has it decides.

| `state` | Meaning | Answer of the service |
|---|---|---|
| `requested` | The service stated the source. It is analysed, which is a paid call | `200` `stated` |
| `not_available` | The service has the source and does not hand it over now, for example a repository that is not tracked | `200` `unavailable` |
| `source_gone` | No service has the source | `404` with a code that ends with `.library.source_not_found`, from each |
| `waiting` | The service, or one that can be the owner, does not answer now. Edge asks again | `5xx`, or none within 5 seconds |
| `when_changed` | A service that can be the owner has no such route or is not configured. The item appears when its content changes | `404` without that code |

- The block has ended by then, so the page of the source cannot offer the return again. So Edge stores the return in
  `operations.library_returns` before it asks. It asks again after 10 seconds, then up to 10 minutes apart, for one day.
  An import of an archive, for example, holds the account for minutes. The row goes with the first answer, whatever it
  says, and with a new deletion of the source. After a day without an answer the item appears when its content changes.
- When Knowledge does not answer, the return is `503` and nothing is stored. The same request again is safe.
- Tags and highlights do not come back.
- An article has no return. It comes back when the user sends the link or the file again.

## After a restore

A row of `library_deletions` stays for good. A database from an older dump can have items that were deleted after it.
So the operator copies the rows of the newest dump and opens them again
([deploy/backup/README.md](../../deploy/backup/README.md#repeat-the-deletions-of-the-library)).

- A row with `reopened_at` goes after the new ones, and is asked of each service again. The operation of the row does
  not have to exist.
- A reopened row holds the automatic captures of its user until its first try and no longer. When that try fails, a
  feed can capture the page again. The next good try deletes only what is older than the request.
- What the user captured after the request stays. A source of the other families that the user brought back after the
  request is deleted again, because the time of the return is not in the older dump. The user can bring it back again.

Tests: `crates/operations/tests/library_deletions.rs`, `crates/public-api/tests/library_removal.rs`,
`crates/public-api/tests/feed_reader.rs`, `crates/feeds/tests/removed.rs`, `services/edge/tests/boot_feeds.rs`.
