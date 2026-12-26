# ADR-0020: Edge reads feeds through the extractor

> Status: Accepted
> Date: 2026-12-26

## Context

A user subscribes to RSS and Atom feeds, and new entries become captures. `docs/ARCHITECTURE.md` S9 names the polling
of feeds as a possible adapter of `ratatoskr-ingest`. That idea came before the processes had their rights on the
host. Someone has to decide when a feed is read, and someone has to open the connection to a site.

## Decision

1. **`ratatoskr-extractor` fetches and parses a feed.** It has the defence against addresses of internal services, the
   limits for redirects and sizes, and a way to the internet. No process of Platform gets such a way.
2. **Edge decides, in one more background loop.** It keeps the subscriptions, asks the extractor over loopback for
   one feed at a time, stores what is new and captures entries within the bounds of the day.
3. **The time of the next read is a column.** A restart reads only what is due. A claim moves that time by ten
   minutes, so a read that a restart cut off is repeated by itself.
4. **One user after another holds an advisory lock.** The bounds of the day and "this page is captured already" are
   facts about all feeds of a user, so the lock of one row does not protect them.

## Options considered

| # | Option | Outcome |
|---|---|---|
| a | `ratatoskr-ingest` polls | **Rejected.** It is the process that takes unauthenticated traffic, and its database role can do almost nothing. It would need rights on the subscriptions, the operations and the users. |
| b | `ratatoskr-scheduler` publishes a command for each read | **Rejected.** Each occurrence is an operation of a user. A read every hour for each feed would fill the list of their operations. The answer would need a contract on the bus. |
| c | The extractor keeps the subscriptions | **Rejected.** The user, the bounds and the operations are here, and the public API would read the state of another service. |
| d | Edge decides and the extractor reads | **Chosen.** Edge has the schema, such loops and loopback clients already (ADR-0013, ADR-0014, ADR-0015). |

## Consequences

- S9 of `docs/ARCHITECTURE.md` no longer lists the polling of feeds. Ingest stays the door for sources that push.
- No grant changes: only Edge uses the new tables.
- Without the extractor nothing is read, and a feed keeps its state. That does not count as a failure of the feed.
- The rules and their numbers are in `docs/specs/feeds.md`.
