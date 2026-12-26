# Feeds

How a user subscribes to RSS and Atom feeds and captures their entries. The code is `crates/feeds` and
`crates/public-api/src/feeds.rs`, and the state is `platform_ingest.feeds`, `feed_entries` and `feed_usage`.

Nothing reads a feed yet. `ApiState::feeds_read` is false in every deployment, so `POST /v1/feeds` answers `503`
`edge.upstream_unavailable`, and no capability names the feeds.

## Subscriptions

- Every route needs a session and sees only the feeds of its user. The feed of another user and one that does not
  exist are the same `404 platform.resource.not_found`. Every answer carries `Cache-Control: no-store`.
- `POST /v1/feeds` takes the `http` or `https` address of a feed or of a site. An address without a scheme becomes
  `https`, and the fragment is dropped. An address with a user name or a password, with a port other than 80 and 443,
  or with more than 2048 characters, is `400`.
- An address can hold a private token in its query or in its path. So Platform logs neither the address, nor the one of
  the feed, nor those of the entries.
- The answer is `201`, and it does not wait for a read. The same address again, or the feed that Platform found at
  another address of the user, is `200` with the subscription that exists. Nothing in it changes. So the request
  needs no `Idempotency-Key`.
- A user has at most 200 subscriptions. One more is `409 platform.feed.limit_reached`.
- Every new entry is captured without a further step, within the bounds of the day. `capture_newest`, 0 to 5 with the
  default 0, says how many of the entries that are there already are captured too.
- The state follows from the stored facts:

| `state` | Meaning |
|---|---|
| `pending` | The first read has not ended yet |
| `choosing` | The address names 2 to 10 feeds; they are in `candidates` |
| `active` | The last read ended well |
| `failing` | The last read failed; `last_error` says why and `next_read_at` when Platform tries again |
| `paused` | Platform does not read the feed; `paused_reason` says why |

| `paused_reason` | Meaning |
|---|---|
| `user` | The user paused it |
| `no_feed` | The first read found no feed that Platform can read; `last_error` says why |
| `gone` | The site says that the feed is gone for good |
| `failing` | Every read failed for weeks |
| `duplicate` | The user has the same feed through another subscription |

- `PATCH /v1/feeds/{feed_id}` changes the title, `daily_captures` (1 to 50, 10 by default) and the pause. An empty title
  brings the title of the feed back.
- The same route takes the choice: `feed_url` is the `url` of one of the `candidates`, and the feed is due at once.
  Another address is `400`. When the user has the chosen feed already, this subscription is paused as `duplicate`. To
  follow several feeds of a site, the user adds the address of each. `paused: false` in the state `choosing` looks at
  the address again.
- The end of a pause of the user keeps the time of the next read. The end of a pause that Platform set forgets the
  failures, and the feed is due at once.
- `DELETE /v1/feeds/{feed_id}` ends the subscription and deletes its entries. The captures stay, and those that run go
  on.

## Entries

- `GET /v1/feeds/{feed_id}/entries` lists what Platform saw, the newest first, by a cursor and with an optional `state`.

| `state` | Meaning |
|---|---|
| `known` | It was there before the subscription |
| `waiting` | It waits for its turn within the bounds of the day |
| `skipped` | It waited too long for its turn; only the user can capture it |
| `captured` | It has an operation: `operation_id`, `operation_status` and, after the analysis, `analysis_id` |

- An entry keeps its title and its address and no content. Two entries of one feed with the same address are one.

## The bounds of a day

- A feed begins at most `daily_captures` captures without a click on a day in UTC, and all feeds of a user together at
  most `RATATOSKR__FEEDS__DAILY_CAPTURES`: 20 by default, 0 to 500 (rule V29). The list of the subscriptions shows both
  the number of today and this bound.

## The capture of an entry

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
- A capture by a click counts for no bound of the day.
- A failure raises no notification, because the list of the entries shows it.
  `operations.operations.from_feed` records this when the operation is accepted. The operation is in
  `GET /v1/operations` like every other, and its `origin` is `feed`. For every other operation `origin` is null.

Tests: `crates/public-api/tests/feeds.rs`, `crates/core/tests/config_feeds.rs`,
`crates/operations/tests/failure_notification.rs`.
