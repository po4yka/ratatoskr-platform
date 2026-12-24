# Bus topology

The JetStream streams, durable consumers and key-value bucket that Edge creates, and what each NATS identity
may do with them. Every service of the fleet depends on it. The fleet view is `docs/specs/fleet-bus-topology.md`
of `ratatoskr-workspace`.

## What Edge creates

- At startup Edge declares the streams `ratatoskr_commands` (`cmd.>`) and `ratatoskr_events` (`evt.>`), then
  every fixed durable, then the bucket `browser_worker_completions` with a maximum age of 24 hours.
- `crates/eventing/src/stream.rs` holds the table of durables, and
  [deploy/nats/README.md](../../deploy/nats/README.md) shows it to operators with the owner of each one. A row
  states the stream, filter, ack policy, deliver policy, ack wait and max-deliver. Every durable is a pull
  consumer with instant replay and no deliver subject.
- A durable that exists with other settings makes startup fail with a bus error that names it. Edge never
  changes, replaces or widens it. A matching durable keeps its cursor, and a second provisioning changes
  nothing.
- A service checks its durable at startup and never creates one.

Durables with a role of their own:

| Durable | Filter on `ratatoskr_events` | Settings |
|---|---|---|
| `ratatoskr_telegram_notifications` | `evt.platform.notification.raised.v1` | explicit ack |
| `ratatoskr_chatgpt_deletion_acks`, `ratatoskr_claude_deletion_acks`, `ratatoskr_x_deletion_acks`, `ratatoskr_instagram_deletion_acks`, `ratatoskr_threads_deletion_acks` | `evt.knowledge.deletion.acknowledged.v1` | explicit ack, deliver all, 30 s ack wait, unlimited redelivery |
| `ratatoskr_knowledge_notes_files` | `evt.notes.file.changed.v1` | explicit ack, deliver all, 120 s ack wait, unlimited redelivery |
| `ratatoskr_knowledge_notes_vaults` | `evt.notes.vault.>` | the same |

Each deletion producer has its own acknowledgement durable, so one producer never consumes a message that another
still needs.

## Who may do what

`deploy/nats/ratatoskr.conf` defines exactly fifteen identities: `EDGE` and fourteen services.

- Only `EDGE` may publish `$JS.API.>`, `cmd.>` and any `$JS.ACK.>`. No other identity can create or change a
  consumer or stream, or read stream messages directly. No identity, `EDGE` included, may delete or purge a
  stream.
- Each fixed durable has exactly one owner identity. Only the owner may inspect it, fetch from it and
  acknowledge on it. A request about another identity's durable gets no answer.
- No stanza but `EDGE` allows a publish that starts with `$JS.API.STREAM.`. The one exception is the browser
  worker, which reads `$JS.API.STREAM.INFO.KV_browser_worker_completions` and the entries of its own bucket.
- Every other identity subscribes only to `_INBOX_<name>.>`, with its name in lower case and the underscores
  kept, and connects with `custom_inbox_prefix` set to that prefix. `EDGE` keeps `_INBOX.>`. A subscription to
  the shared namespace or to another prefix raises a permissions violation in the client's event callback.
- `max_payload` is `8MB`, because archive and document facts are inline envelopes. The message size limits of the
  streams are separate and unchanged.
- The file works through a published container port: an Edge client completes a JetStream request within ten
  seconds.

Rules for single identities:

- `KNOWLEDGE` alone publishes `evt.knowledge.deletion.acknowledged.v1`, and alone reads the two notes durables.
  It also publishes `evt.platform.operation.reported.v1`, because it ends the analysis of a capture.
- Only `EDGE`, `KNOWLEDGE`, `SITES` and `VAULT` publish `evt.platform.notification.raised.v1`.
- `CHATGPT`, `CLAUDE`, `X`, `INSTAGRAM` and `THREADS` each read only their own acknowledgement durable.
- `CHATGPT` and `CLAUDE` publish one command, `cmd.platform.stream_erasure.requested.v1`.
- `NOTES` publishes `evt.notes.vault.connected.v1`, `evt.notes.vault.disconnected.v1`,
  `evt.notes.file.changed.v1`, `evt.notes.conflict.raised.v1`, `evt.notes.conflict.resolved.v1` and
  `evt.platform.operation.reported.v1`. It owns the durable `ratatoskr_notes_write_requests`.
- `TELEGRAM` may only inspect, fetch from and acknowledge `ratatoskr_telegram_notifications`. It cannot create
  a consumer, use another durable, subscribe to `evt.>` or publish a command or an event.

Tests: `crates/eventing/tests/nats_permissions.rs`.

## The Telegram deployment profile

`deploy/nats/README.md` holds the stream, durable, filter, public NKey placeholder, owner of the seed file,
provisioning order and safe rollback. Structural checks and a test on a real local JetStream server prove that
the profile agrees with the constants in the code and with the effective permissions. That test uses generated
NKeys and no production credential. The repository holds only a public NKey placeholder and the path of a seed
file that root owns, never a usable seed.

## Erasing stream messages

A producer can ask Edge to erase its own facts from `ratatoskr_events`, because only Edge can delete one.

- Edge reads `cmd.platform.stream_erasure.requested.v1` through the durable `platform_stream_erasure`.
- For each sequence that the command names, Edge erases the message only when all three hold:
  - its subject is one of the seven `evt.ai_archive.*` subjects that carry content, and never
    `evt.ai_archive.subject.tombstoned.v1`;
  - its envelope `producer` is the producer of the command;
  - its envelope `tenant_id` is the `owner` in the command.
- Any other stored message survives and counts as refused. A sequence that is gone counts as missing.
- Edge terminates the command without a retry when its producer is not `ratatoskr-chatgpt` or
  `ratatoskr-claude`, its `tenant_id` differs from `payload.owner`, or its `aggregate_id` differs from
  `payload.request_ref`.
- Each command writes one audit row with the counts of erased, missing and refused sequences, and no message
  content. The inbox absorbs a repeat of the same command id, so it writes no second row.
- `platform_stream_erasure_total{outcome}` counts the results.

## Projection consumers

Edge turns bus events into what it serves with three consumers: `operation_reports`
(`EDGE_PROJECTION_CONSUMER`), `notes_conflicts` and `site_events`. Each one runs on its own, so a stop of one
does not touch the other two.

- A consumer stops when the broker ends its subscription, when it cannot declare its durable, or when it panics.
  Edge logs `a projection consumer stopped` at once, with `projection`, `error` and `restart_in_seconds`.
- While a consumer has no open subscription, the check `projections` of `/health/ready` fails with
  `dependency_unavailable` and the answer is `503`. This is also the state before the first subscription opens.
- Edge starts the consumer again in the same process after 1 second. Each failure in a row doubles the wait, up to
  60 seconds. A consumer that ran for 60 seconds or longer starts again at 1 second.
- A restart creates a durable that is gone. The new durable reads the stream from its start, and the inbox drops
  what was already applied.

Tests: `services/edge/tests/projection_supervision.rs`, `services/edge/src/projections.rs`.

## Lag, stream state and alerts

- Edge samples the bus every 15 seconds: each fixed durable, the Telegram, AI-archive report and social-capture
  durables, and its own consumers.
- Per durable, labelled `stream` and `durable`: `platform_bus_consumer_pending`,
  `platform_bus_consumer_ack_pending`, `platform_bus_consumer_redelivered` and
  `platform_bus_consumer_oldest_unacked_age_seconds`.
- Per stream, labelled `stream`: `platform_bus_stream_messages`, `platform_bus_stream_bytes`,
  `platform_bus_stream_max_bytes` and `platform_bus_stream_oldest_message_age_seconds`.
- The oldest unacked age is the age of the first message after the acknowledgement floor that matches the filter,
  by its own stream timestamp. It is 0 when the consumer is caught up.
- A failed sample keeps the last value. A durable that does not exist is skipped without an error.

`deploy/monitoring/ratatoskr-bus-alerts.rules.yml` defines `RatatoskrKnowledgeConsumerLag`,
`RatatoskrKnowledgeConsumerNearRetention`, `RatatoskrKnowledgeConsumerBacklog`,
`RatatoskrEventsStreamNearCapacity`, `RatatoskrConsumerRedeliveryStorm` and `RatatoskrUnacknowledgedTombstones`.
Each has an `expr`, a `for`, a `severity` label and a `summary` annotation. Every series in an expression is a
constant of `platform_telemetry::metrics`, or a name in the producer allow-list of that file.
