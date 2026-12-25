# Channel digests

The Edge routes through which a user manages channel-digest subscriptions, asks for a digest run and reads the
results. `ratatoskr-channel-digests` does the work.

## Commands

| Route | Command in the outbox |
|---|---|
| `PUT /v1/channel-digests/subscriptions/{channel_username}` | `cmd.channel_digest.subscription.set_requested.v1` |
| `POST /v1/channel-digests/runs` | `cmd.channel_digest.run.requested.v1` |

- Both need an `Idempotency-Key` and answer `202` with the operation id.
- The operation, one contract command, the idempotency record and the audit record commit in one transaction. The
  command passes the publication check of its contract.
- A retry with the same key and body returns the original operation without a second outbox row. The same key with
  another body, or for another channel, is `409`.
- A username that is not canonical, for example uppercase or shorter than five characters, is `400` and stores
  nothing.
- A run covers the 24 hours before acceptance. The window is closed-open and ends at the acceptance instant, and
  the on-demand trigger carries the same instant.

## The end of an operation

The digest service reports it, and Platform keeps its error code as it is: there is no list of allowed codes. A run
whose channels Telegram does not know fails with `channel_digest.channels_not_found`, not retryable. The
subscriptions then have the `read_state` `not_found`, so the client can say which name to correct.

## Reads

- `GET /v1/channel-digests/subscriptions`, `GET /v1/channel-digests/results` and
  `GET /v1/channel-digests/results/{result_id}` call the channel-digests API on its loopback listener, with the
  service secret and the user id of the caller.
- They answer with the view types of the contract and `Cache-Control: no-store`. Their members are described in
  `docs/specs/channel-digest-contracts.md` of `ratatoskr-contracts`. An answer that breaks a bound of these types, for
  example a recap without a topic, is an invalid body.
- Both lists take `page_size`, 1 to 100, and `cursor`, and pass them on unchanged. The `cursor` is the `next_cursor` of
  the page before; the last page has none. A value outside 1 to 512 characters from `A-Z a-z 0-9 _ -`, and any other
  parameter, is `400` and does not reach the service.

| Upstream | Answer |
|---|---|
| `404` | `404` |
| `400`, which can only be about the cursor or the id | `400` (`platform.request.invalid`) |
| Not configured, or a transport failure | `503` (`edge.upstream_unavailable`) |
| No answer in time | `504` (`edge.upstream_timeout`) |
| Any other failure, an invalid body or an oversize body | `502` (`edge.upstream_invalid_response`) |

Without a configured listener the reads answer `503`, and the command routes still accept requests.

## Capability

`channel_digests.manage` in `GET /v1/capabilities` tells a client that it can offer all of this. It is there while all
of these hold:

- the database is reachable and a bus is configured;
- `channel_digests.listener` is configured;
- the last probe of the service answered `200`.

About every 15 seconds Edge sends `GET /ready` to the listener, with the service secret and without an owner, and
waits 5 seconds at most. Any other answer, `401` for a wrong secret included, removes the name. No request of a client
starts a probe. Before the first probe the name is absent.

The name is about the API of the service. When its worker has no Telegram session, the routes still answer and the name
stays. The name does not close a route: the commands are accepted without it.

Tests: `crates/public-api/tests/channel_digests_reads.rs`, `services/edge/tests/boot_receivers.rs`.

## Configuration

- `channel_digests.listener` must be a loopback address on port 8098. The listener and
  `channel_digests.service_secret` must be present together; one without the other is refused at startup with a
  violation that names the section.
- The secret is never printed.
