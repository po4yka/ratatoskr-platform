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

## Reads

- `GET /v1/channel-digests/subscriptions`, `GET /v1/channel-digests/results` and
  `GET /v1/channel-digests/results/{result_id}` call the channel-digests API on its loopback listener, with the
  service secret and the user id of the caller.
- They answer with the view types of the contract and `Cache-Control: no-store`.

| Upstream | Answer |
|---|---|
| `404` | `404` |
| Not configured, or a transport failure | `503` (`edge.upstream_unavailable`) |
| No answer in time | `504` (`edge.upstream_timeout`) |
| Any other failure, an invalid body or an oversize body | `502` (`edge.upstream_invalid_response`) |

Without a configured listener the reads answer `503`, and the command routes still accept requests.

## Configuration

- `channel_digests.listener` must be a loopback address on port 8098. The listener and
  `channel_digests.service_secret` must be present together; one without the other is refused at startup with a
  violation that names the section.
- The secret is never printed.
