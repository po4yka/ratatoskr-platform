# Feeds

How a user subscribes to RSS and Atom feeds and captures their entries. The code is `crates/feeds` and
`crates/public-api/src/feeds.rs`, and the state is `platform_ingest.feeds`, `feed_entries` and `feed_usage`.

Why Edge does this and `ratatoskr-extractor` reads the feeds is in [ADR-0020](../adr/0020-feed-reading.md).

No deployment reads a feed yet, because the extractor has no route for it. The rules below for a read and for the
automatic captures are in `crates/feeds`, and Edge does not start them. `ApiState::feeds_read` is false, so
`POST /v1/feeds` answers `503` `edge.upstream_unavailable`, and no capability names the feeds.

## Subscriptions

- Every route needs a session and sees only the feeds of its user. The feed of another user and one that does not
  exist are the same `404 platform.resource.not_found`. Every answer carries `Cache-Control: no-store`.
- `POST /v1/feeds` takes the `http` or `https` address of a feed or of a site. An address without a scheme becomes
  `https`, and the fragment is dropped. An address with a user name or a password, or with more than 2048 characters,
  is `400`. An address can hold a private token in its query, so Platform does not log it.
- The answer is `201`, and it does not wait for a read. The same address again, or the feed that Platform found at
  another address of the user, is `200` with the subscription that exists. Nothing in it changes. So the request
  needs no `Idempotency-Key`.
- A user has at most 200 subscriptions. One more is `409 platform.feed.limit_reached`.
- `capture` says what happens to a new entry: `automatic`, the default, or `manual`. `capture_newest`, 0 to 5 with
  the default 0, says how many of the entries that are there already the first read may capture.
- The state follows from the stored facts:

| `state` | Meaning |
|---|---|
| `pending` | The first read has not ended yet |
| `active` | The last read ended well |
| `failing` | The last read failed; `last_error` says why and `next_read_at` when Platform tries again |
| `paused` | Platform does not read the feed; `paused_reason` is `user`, `gone`, `failing` or `duplicate` |

- `PATCH /v1/feeds/{feed_id}` changes the title, the mode, `daily_captures` (1 to 50, 10 by default) and the pause. An
  empty title brings the title of the feed back.
- A change to `manual` makes `new` of the entries that are `waiting`. A change to `automatic` captures nothing that
  is there already.
- The end of a pause of the user keeps the time of the next read. The end of a pause that Platform set forgets the
  failures, and the feed is due at once.
- `DELETE /v1/feeds/{feed_id}` ends the subscription and deletes its entries. The captures stay, and those that run go
  on.

- A subscription of a user whose status is `suspended` is not read. The hourly sweep of Edge deletes the subscriptions
  of a user whose status is `deleted`.

## Reads

- Edge reads the feed that is due the longest, one at a time. The next read is stored in `next_read_at`.
- A read goes to the feed that was found before, with its `ETag` and `Last-Modified`. The first read, and every read
  after three failures in a row, goes to the address of the user without them.
- After a read that ended well the next one is due after the time that the feed asks for, at least 30 minutes and at
  most 24 hours, or after 1 hour when it asks for nothing.
- After a failure it is due after 1 hour, and the time doubles with each further failure up to 24 hours. A
  `Retry-After` that is longer wins, up to 7 days.
- Up to a tenth is added to each of these times, so that feeds which were added together drift apart.
- A feed that is `gone` is paused at once. Any other one is paused as `failing` after at least 10 failures in a row over
  at least 21 days.
- When the extractor does not answer, the feed keeps its state and is due again after 5 minutes.
- When a read leads to a feed that the user has through another subscription, this one is paused as `duplicate`.

## Entries

- `GET /v1/feeds/{feed_id}/entries` lists what Platform saw, the newest first, by a cursor and with an optional `state`.

| `state` | Meaning |
|---|---|
| `known` | It was there before the subscription |
| `new` | It waits for the user |
| `waiting` | It waits for its turn within the bounds of the day |
| `skipped` | It waited too long for its turn; only the user can capture it |
| `captured` | It has an operation: `operation_id`, `operation_status` and, after the analysis, `analysis_id` |

- An entry keeps its title and its address and no content. Two entries of one feed with the same address are one.
- The entries of the first read are `known`, except the newest `capture_newest`, which are `waiting`.
- An entry that appears later is `waiting` in the mode `automatic` and `new` in the mode `manual`. It is `known` when
  its date is before the subscription or more than 30 days ago, so that a site that is built again brings no flood.
- Platform looks at the newest 200 entries of a read. The dates give the order when every entry has one, and otherwise
  the feed does.
- An entry whose link is no `http` or `https` address, has a user name or a password, or is longer than 2048 characters
  is not stored.
- Platform forgets an entry that left the feed 90 days before the last change of the feed, and those beyond the newest
  1000 of a feed.

## Automatic captures

- Platform captures the entries that are `waiting`, the newest first, when all of this holds:
  - the feed has fewer than its `daily_captures` automatic captures on this day in UTC;
  - all feeds of the user together have fewer than 20;
  - fewer than 3 captures of entries of the user run;
  - the capture of the user that ended last on this day did not end with `knowledge.analysis.deferred`. Such an end
    shows that the model budget is used up.
- An entry above a bound waits for a later day. After 7 days it is `skipped`.
- The entries of a feed that the user paused stay `waiting` and are not captured. Those of a feed that Platform paused
  are.
- A failed automatic capture is not repeated. The user can request it again.
- The end of a subscription gives no captures of the day back: `feed_usage` counts for the user.
- Knowledge raises `analysis_ready` for each analysis that it had to defer, also for the entry of a feed. The last two
  conditions above keep that at about 3 messages after a day whose budget was used up.

## The capture of an entry by the user

- `POST /v1/feeds/{feed_id}/entries/{entry_id}/capture` captures the page of the entry in every state. The answer is
  `202` with the operation and its status.
- It is a URL capture as in [content-capture.md](content-capture.md): the kind `content.capture.submit`, the command
  `content.capture.requested.v1` and an audit record `feed.entry.capture`.
- It always goes to the extractor, also when the link leads to a post of X, Instagram or Threads. A program chose the
  link, as with a webhook. To save such a post in the library of its provider, the user sends its link.
- The operation holds the key `feed:<entry_id>`. A repeat returns the same operation. When that one failed, was
  cancelled or does not exist any more, a repeat makes a new one with the key `feed:<entry_id>:<previous operation>`.
- A page that another feed of the user led to is captured once, and both entries show the same operation. Platform
  does not compare it with the links that the user sent.
- A capture by the user counts for no bound of the day.
- A failure raises no notification, because the list of the entries shows it.
  `operations.operations.from_feed` records this when the operation is accepted. The operation is in
  `GET /v1/operations` like every other.

Tests: `crates/feeds/tests/reading.rs`, `crates/feeds/tests/automatic.rs`,
`crates/public-api/tests/feeds.rs`, `crates/operations/tests/failure_notification.rs`.
