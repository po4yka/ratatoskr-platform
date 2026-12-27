# Feeds

How a user subscribes to RSS and Atom feeds and captures their entries. The code is `crates/feeds` and
`crates/public-api/src/feeds.rs`, and the state is `platform_ingest.feeds`, `feed_entries`,
`feed_news` and `feed_usage`.

Why Edge does this and `ratatoskr-extractor` reads the feeds is in [ADR-0020](../adr/0020-feed-reading.md).

## The feed reader

- Edge calls `POST /internal/feeds/read` of the extractor on `RATATOSKR__FEEDS__READER__LISTENER`, a loopback address on
  port 8102, with the secret `RATATOSKR__FEEDS__READER__SERVICE_SECRET` (rule V30). The route is in
  `docs/specs/feed-reader.md` of `ratatoskr-extractor`. A call has 40 seconds.
- Without these two settings nothing is read, and `POST /v1/feeds` answers `503` `edge.upstream_unavailable`. The other
  routes work.
- The capability `feeds.manage` is there while the database is reachable, the bus is configured and the last background
  probe found the route and its secret accepted. The probe is a call without a body, which reads no feed.
- `last_error` follows from the answer of the extractor:

| `last_error` | Answer |
|---|---|
| `unreachable` | `dns`, `transport`, `timeout`, `redirect`, a status of 500 or above |
| `refused` | A status from 400 to 499 without its own word |
| `not_found`, `gone`, `rate_limited` | The status 404, 410 or 429 |
| `no_feed` | `not_a_feed` |
| `unreadable` | `malformed`, `unsafe_document`, or an answer that Edge cannot read |
| `too_large` | `too_large` |
| `address_denied` | `url_invalid`, `address_denied`, or a request that the extractor refuses |

- `platform_feed_reads_total{outcome}` counts the reads. Neither it nor a log line names a feed.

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
- `POST /v1/feeds/import` takes the subscriptions of another reader as an OPML document in UTF-8, as the raw body with
  at most the 1 MiB of any request. Each `outline` with an `xmlUrl` is a feed, also in a folder.
  - The answer counts the feeds: `added`, `existing` (the user has them, or the document repeats them), `refused` (an
    address that `POST /v1/feeds` refuses) and `over_limit` (the user has 200 subscriptions).
  - Titles and folders are not kept, and `capture_newest` is 0 for each feed. All of them are due at once, and the
    loop reads one after another.
  - A document that is broken, cut, not in UTF-8 or no OPML is `400`, and then nothing is added. No entity that it
    declares is expanded, so a document that uses one is broken.
  - The same document again adds nothing, so the request needs no `Idempotency-Key`.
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
- A subscription of a user whose status is `suspended` is not read. The hourly sweep of Edge deletes the subscriptions
  of a user whose status is `deleted`.

## Reads

- Edge reads the feed that is due the longest, one at a time, with a second between two reads. It looks for one every 5
  seconds when none is due. The next read is stored in `next_read_at`.
- A read goes to the feed that was found before, with the `ETag` and the `Last-Modified` of its last answer. The first
  read goes to the address of the user, and so does the next read each time after three failures in a row.
- A redirect changes the stored feed only when the site says that it is for good.
- When the address is a page that names feeds:
  - one feed is taken without a question and read at once;
  - several, at most 10, give the state `choosing`, and nothing is read until the user chooses;
  - when the feed that fails is still among them, that is one failure more.
- After a read that ended well the next one is due after the time that the feed asks for, at least 30 minutes and at
  most 24 hours, or after 1 hour when it asks for nothing.
- After a failure it is due after 1 hour, and the time doubles with each further failure up to 24 hours. A
  `Retry-After` that is longer wins, up to 7 days.
- Up to a tenth is added to each of these times, so that feeds which were added together drift apart.
- A host that was off for a week reads each feed once, not once for each missed time.
- A feed that is `gone` is paused at once.
- Before the first read that ended well, `no_feed`, `too_large` and `address_denied` pause the subscription at once with
  the reason `no_feed`, because another try cannot help.
- Any other feed is paused as `failing` after at least 10 failures in a row over at least 21 days.
- When the extractor does not answer or is busy, the feed keeps its state and is due again after 5 minutes.
  Edge asks for no other feed for one minute.
- When a read leads to a feed that the user has through another subscription, this one is paused as `duplicate`.

## Entries

- `GET /v1/feeds/{feed_id}/entries` lists what Platform saw, the newest first, by a cursor and with an optional `state`.

| `state` | Meaning |
|---|---|
| `known` | It was there before the subscription |
| `waiting` | It waits for its turn within the bounds of the day |
| `skipped` | It waited too long for its turn, or the user [deleted its page](library-deletion.md#automatic-captures); only the user can capture it |
| `captured` | It has an operation: `operation_id`, `operation_status` and, after the analysis, `analysis_id`. When the item was deleted, `item_removed` is true and there is no `analysis_id` |

- An entry keeps its title and its address and no content. Two entries of one feed with the same address are one.
- The entries of the first read are `known`, except the newest `capture_newest`, which are `waiting`.
- An entry that appears later is `waiting`. It is `known` when its date is more than a day before the subscription or
  more than 30 days ago, so that a site that is built again brings no flood. The day is there because some sites date an
  entry with a day only.
- Platform looks at the newest 200 entries of a read. The dates give the order when every entry has one, and otherwise
  the feed does.
- An entry whose link is no `http` or `https` address, has a user name or a password, or is longer than 2048 characters
  is not stored.
- An entry stays as long as it is in the feed. Platform forgets it at the first changed read that comes more than 90
  days after the last one that had it. Of the entries that are not in the feed it keeps no more than the newest 1000 of the
  subscription.
- An answer that the extractor had to cut does not say what left the feed, so every known entry counts as seen.

## Automatic captures

- Platform captures the entries that are `waiting`, the newest first, when all of this holds:
  - the feed has fewer than its `daily_captures` automatic captures on this day in UTC;
  - all feeds of the user together have fewer than `RATATOSKR__FEEDS__DAILY_CAPTURES`: 20 by default, 0 to 500 (rule
    V29);
  - fewer than 3 captures of entries of the user run;
  - the capture of the user that ended last on this day did not end with `knowledge.analysis.deferred`. Such an end
    shows that the model budget is used up;
  - no [deletion from the library](library-deletion.md#automatic-captures) holds the captures of the user;
  - the extractor said that the user did not delete the page.
- An entry above a bound waits for a later day. After 7 days it is `skipped`.
- With a bound of 0 only a click captures an entry.
- `GET /v1/feeds` shows the captures of today and the bound of all feeds. Each subscription shows its own as
  `captures_today` and `daily_captures`.
- The entries of a feed that the user paused stay `waiting` and are not captured. Those of a feed that Platform paused
  are.
- A failed automatic capture is not repeated. The user can request it again.
- The end of a subscription gives no captures of the day back: `feed_usage` counts for the user.
- Knowledge raises `analysis_ready` for each analysis that it had to defer, also for the entry of a feed. The last two
  conditions above keep that at about 3 messages after a day whose budget was used up.

## The message of a day

- Edge tells the user the news of the feeds in one message a day, at the hour `RATATOSKR__FEEDS__NEWS_HOUR` in UTC
  (0 to 23, 6 by default, rule V31). No entry has a message of its own, and a day without news has none.
- News are the entries that came since the last message and are not `known`, and the feeds that Platform stopped reading
  since then: `gone`, `failing`, `no_feed` and `choosing`. A pause of the user and a `duplicate` are no news.
- A feed that stopped is told once. It is told again when a read ended well in between, or when the reason is another
  one.
- The message names at most 8 feeds with their number of entries, the most first, and at most 4 that stopped with the
  reason. A name is the title, on one line and cut to 36 characters, or the host when there is no title. It never
  holds the rest of an address. The text is English, as in the notices of `ratatoskr-channel-digests`. The contract
  bounds the text to 1024 bytes, so in a long text all names are cut further, and the link stays whole.
- The link is `<RATATOSKR__IDENTITY__WEB_ORIGIN>/feeds`. Without that setting the message names the place in Ratatoskr.
- It is a `platform.notification.raised.v1` of the class `watch_triggered` without an operation. Telegram shows its
  title and its detail. `/settings notification watch_triggered off` in the bot switches it off, and the quiet hours
  of the bot hold it back until they end.
- `feed_news.told_until` is set in the transaction that queues the message, under the lock of the user. So a restart or
  a second process sends no second one.
- When Edge was off at the hour, the message goes out after its start, and one message covers all the days that were
  missed.
- Without the feed reader nobody is told anything.

## The capture of an entry by a click

- `POST /v1/feeds/{feed_id}/entries/{entry_id}/capture` captures the page of the entry in every state. The answer is
  `202` with the operation and its status.
- It is a URL capture as in [content-capture.md](content-capture.md): the kind `content.capture.submit`, the command
  `content.capture.requested.v1` and an audit record `feed.entry.capture`.
- It always goes to the extractor, also when the link leads to a post of X, Instagram or Threads. A program chose the
  link, as with a webhook. To save such a post in the library of its provider, the user sends its link.
- The operation holds the key `feed:<entry_id>`. A repeat returns the same operation. When that one failed, was
  cancelled, got no analysis for good, lost its item to a [deletion](library-deletion.md) or does not exist any more, a
  repeat makes a new one with the key `feed:<entry_id>:<previous operation>`.
- A page that another feed of the user led to is captured once, and both entries show the same operation. Platform
  does not compare it with the links that the user sent.
- An automatic capture takes an operation without an analysis as it is, so nobody pays for a second try without a
  click.
- A capture by a click counts for no bound of the day.
- A failure raises no notification, because the list of the entries shows it.
  `operations.operations.from_feed` records this when the operation is accepted. The operation is in
  `GET /v1/operations` like every other, and its `origin` is `feed`. For every other operation `origin` is null.

Tests: `crates/feeds/tests/removed.rs`, `crates/feeds/tests/reading.rs`, `crates/feeds/tests/automatic.rs`, `crates/feeds/tests/news.rs`,
`crates/feeds/tests/opml.rs`, `crates/public-api/tests/feeds.rs`, `crates/public-api/tests/feed_reader.rs`,
`services/edge/tests/boot_feeds.rs`, `crates/core/tests/config_feeds.rs`,
`crates/operations/tests/failure_notification.rs`.
