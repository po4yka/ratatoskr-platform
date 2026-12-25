# Bus credentials

`ratatoskr.conf` is the only deployed ACL and it holds fifteen nkey identities. `ratatoskr-edge`
is the only one that creates anything: it declares both streams, every fixed durable below and the
completion bucket, and it publishes every command the outbox relay emits and the two events of
Platform's own, `evt.platform.site_approval.changed.v1` (SITE-025) and
`evt.platform.notification.raised.v1` for a failed operation. Every other identity can
inspect, pull from and acknowledge only the durables it owns, publish only the subjects it
produces, and receive only replies on its own inbox prefix (below). None of them holds `$JS.API.>`,
`cmd.>` or `evt.>`: an identity allowed to create a consumer could pick a foreign filter and read
another service's messages through its inbox, which is why no identity but Edge may subscribe to the
shared `_INBOX.>` namespace. `ratatoskr-ingest` and `ratatoskr-scheduler` hold
none: they write commands into `operations.outbox` and edge is the only process that moves them
onto the bus (ADR-0013).

Each service that is not Platform carries a byte-equal copy of its own stanza in its repository
(`deploy/nats/identity*.conf`), and a workspace test fails when a copy diverges from this file.

| Identity | Seed file | Environment variable that names it | Used by |
|---|---|---|---|
| `EDGE` | `/etc/ratatoskr/edge.nkey` | `RATATOSKR__BUS__NKEY_SEED_PATH` | `ratatoskr-edge` |
| `TELEGRAM` | `/etc/ratatoskr/telegram.nkey` | `RATATOSKR__NOTIFICATION_BUS__CREDENTIALS_FILE` (dispatcher only) | `ratatoskr-telegram-dispatcher` |
| `CHATGPT` | `/etc/ratatoskr/chatgpt.nkey` | `RATATOSKR__RECEIPT__EVENT_BUS_NKEY_SEED_PATH`, with `RATATOSKR__RECEIPT__EVENT_BUS_URL` | `ratatoskr-chatgpt` |
| `CLAUDE` | `/etc/ratatoskr/claude.nkey` | `RATATOSKR__RECEIPT__EVENT_BUS_NKEY_SEED_PATH`, with `RATATOSKR__RECEIPT__EVENT_BUS_URL` | `ratatoskr-claude` |
| `X` | `/etc/ratatoskr/x.nkey` | `RATATOSKR__BUS__NKEY_SEED_PATH` | `ratatoskr-x` |
| `INSTAGRAM` | `/etc/ratatoskr/instagram.nkey` | `RATATOSKR__BUS__NKEY_SEED_PATH` | `ratatoskr-instagram` |
| `THREADS` | `/etc/ratatoskr/threads.nkey` | `RATATOSKR__BUS__NKEY_SEED_PATH` | `ratatoskr-threads` |
| `EXTRACTOR` | `/etc/ratatoskr/extractor.nkey` | `RATATOSKR__BUS__NKEY_SEED_PATH` | `ratatoskr-extractor` |
| `EXTRACTOR_BROWSER_WORKER` | `/etc/ratatoskr/extractor-browser-worker.nkey` | `BROWSER_NKEY_SEED_PATH` | the extractor's browser worker |
| `KNOWLEDGE` | `/etc/ratatoskr/knowledge.nkey` | `RATATOSKR__CHANNEL_RECAP__BUS_CREDENTIALS_FILE` and `RATATOSKR__INGEST__BUS_CREDENTIALS_FILE` | `ratatoskr-knowledge` |
| `GITHUB` | `/etc/ratatoskr/github.nkey` | `RATATOSKR__BUS__NKEY_SEED_PATH` | `ratatoskr-github` |
| `VAULT` | `/etc/ratatoskr/vault.nkey` | `RATATOSKR__BUS__NKEY_SEED_PATH` | `ratatoskr-vault` |
| `CHANNEL_DIGESTS` | `/etc/ratatoskr/channel-digests.nkey` | `RATATOSKR__BUS__NKEY_SEED_PATH` (worker role only) | `ratatoskr-channel-digests` |
| `NOTES` | `/etc/ratatoskr/notes.nkey` | `RATATOSKR__BUS__NKEY_SEED_PATH` | `ratatoskr-notes` |
| `SITES` | `/etc/ratatoskr/sites.nkey` | `RATATOSKR__BUS__NKEY_SEED_PATH` | `ratatoskr-sites` |

The seed file name is the identity name in lowercase with dashes, which is also what
`render-nats-config` writes (see below).

## Fixed durables and the completion bucket

Edge creates every row below at startup through `platform_eventing::ensure_fixed_topology`,
after it has declared the two streams. All of them are pull consumers with instant replay and no
`deliver_subject`. A service hard-codes the same name and filter and verifies them at startup; it
never creates one. A durable that already exists and differs from its row makes Edge refuse to
start, and Edge never modifies one. The table is copied from the constants in
`crates/eventing/src/stream.rs`, and `services/edge/tests/deployment_profile.rs` fails when a name
or a filter here stops matching them.

| Durable | Stream | Filter | Ack wait | max_deliver | Owner identity |
|---|---|---|---|---|---|
| `platform_edge_projection` | `ratatoskr_events` | `evt.platform.operation.reported.v1` | 30 s | -1 | `EDGE` (created by Edge's own consumer) |
| `platform_ai_archive_chatgpt_projection` | `ratatoskr_events` | `evt.ai-archive.chatgpt.operation.reported.v1` | 30 s | -1 | `EDGE` |
| `platform_ai_archive_claude_projection` | `ratatoskr_events` | `evt.ai-archive.claude.operation.reported.v1` | 30 s | -1 | `EDGE` |
| `ratatoskr_telegram_notifications` | `ratatoskr_events` | `evt.platform.notification.raised.v1` | 30 s | -1 | `TELEGRAM` |
| `ratatoskr_x_browser_capture` | `ratatoskr_commands` | `cmd.x.capture.requested.v1` | 30 s | -1 | `X` |
| `ratatoskr_instagram_browser_capture` | `ratatoskr_commands` | `cmd.instagram.capture.requested.v1` | 30 s | -1 | `INSTAGRAM` |
| `threads_browser_capture` | `ratatoskr_commands` | `cmd.threads.capture.requested.v1` | 30 s | -1 | `THREADS` |
| `ratatoskr_extractor_capture` | `ratatoskr_commands` | `cmd.content.capture.requested.v1` | 30 s | 12 | `EXTRACTOR` |
| `ratatoskr_browser_worker` | `ratatoskr_commands` | `cmd.content.render.requested.v1` | 300 s | 12 | `EXTRACTOR_BROWSER_WORKER` |
| `ratatoskr_knowledge_channel_recap` | `ratatoskr_commands` | `cmd.knowledge.channel_digest_recap.requested.v1` | 30 s | -1 | `KNOWLEDGE` |
| `ratatoskr_channel_digest_subscriptions` | `ratatoskr_commands` | `cmd.channel_digest.subscription.set_requested.v1` | 30 s | -1 | `CHANNEL_DIGESTS` |
| `ratatoskr_channel_digest_runs` | `ratatoskr_commands` | `cmd.channel_digest.run.requested.v1` | 30 s | -1 | `CHANNEL_DIGESTS` |
| `ratatoskr_channel_digest_schedule_occurrences` | `ratatoskr_commands` | `cmd.channel_digest.schedule.occurrence_requested.v1` | 30 s | -1 | `CHANNEL_DIGESTS` |
| `ratatoskr_vault_backup_policy` | `ratatoskr_commands` | `cmd.vault.backup_policy.apply_requested.v1` | 30 s | -1 | `VAULT` |
| `ratatoskr_notes_write_requests` | `ratatoskr_commands` | `cmd.notes.file.write_requested.v1` | 30 s | -1 | `NOTES` |
| `ratatoskr_github_sync_requests` | `ratatoskr_commands` | `cmd.github.sync.requested.v1` | 300 s | -1 | `GITHUB` |
| `ratatoskr_extractor_operation_cancels` | `ratatoskr_commands` | `cmd.platform.operation.cancel_requested.v1` | 30 s | -1 | `EXTRACTOR` |
| `ratatoskr_knowledge_operation_cancels` | `ratatoskr_commands` | `cmd.platform.operation.cancel_requested.v1` | 30 s | -1 | `KNOWLEDGE` |
| `ratatoskr_chatgpt_operation_cancels` | `ratatoskr_commands` | `cmd.platform.operation.cancel_requested.v1` | 30 s | -1 | `CHATGPT` |
| `ratatoskr_claude_operation_cancels` | `ratatoskr_commands` | `cmd.platform.operation.cancel_requested.v1` | 30 s | -1 | `CLAUDE` |
| `ratatoskr_knowledge_documents` | `ratatoskr_events` | `evt.content.document.extracted.v1` | 120 s | -1 | `KNOWLEDGE` |
| `ratatoskr_knowledge_social_sources` | `ratatoskr_events` | `evt.social.source.>` | 120 s | -1 | `KNOWLEDGE` |
| `ratatoskr_knowledge_ai_archive` | `ratatoskr_events` | `evt.ai_archive.>` | 120 s | -1 | `KNOWLEDGE` |
| `ratatoskr_knowledge_repository_requests` | `ratatoskr_events` | `evt.knowledge.repository_analysis.requested.v1` | 120 s | -1 | `KNOWLEDGE` |
| `ratatoskr_knowledge_notes_files` | `ratatoskr_events` | `evt.notes.file.changed.v1` | 120 s | -1 | `KNOWLEDGE` |
| `ratatoskr_knowledge_notes_vaults` | `ratatoskr_events` | `evt.notes.vault.>` | 120 s | -1 | `KNOWLEDGE` |
| `ratatoskr_github_analysis_completed` | `ratatoskr_events` | `evt.knowledge.repository_analysis.completed.v1` | 30 s | -1 | `GITHUB` |
| `ratatoskr_github_analysis_failed` | `ratatoskr_events` | `evt.knowledge.repository_analysis.failed.v1` | 30 s | -1 | `GITHUB` |
| `ratatoskr_github_policy_acknowledged` | `ratatoskr_events` | `evt.vault.backup_policy.acknowledged.v1` | 30 s | -1 | `GITHUB` |
| `ratatoskr_x_extractor_reports` | `ratatoskr_events` | `evt.platform.operation.reported.v1` | 30 s | -1 | `X` |
| `ratatoskr_channel_digest_recap_completed` | `ratatoskr_events` | `evt.knowledge.channel_digest_recap.completed.v1` | 30 s | -1 | `CHANNEL_DIGESTS` |
| `ratatoskr_channel_digest_recap_failed` | `ratatoskr_events` | `evt.knowledge.channel_digest_recap.failed.v1` | 30 s | -1 | `CHANNEL_DIGESTS` |
| `ratatoskr_chatgpt_deletion_acks` | `ratatoskr_events` | `evt.knowledge.deletion.acknowledged.v1` | 30 s | -1 | `CHATGPT` |
| `ratatoskr_claude_deletion_acks` | `ratatoskr_events` | `evt.knowledge.deletion.acknowledged.v1` | 30 s | -1 | `CLAUDE` |
| `ratatoskr_x_deletion_acks` | `ratatoskr_events` | `evt.knowledge.deletion.acknowledged.v1` | 30 s | -1 | `X` |
| `ratatoskr_instagram_deletion_acks` | `ratatoskr_events` | `evt.knowledge.deletion.acknowledged.v1` | 30 s | -1 | `INSTAGRAM` |
| `ratatoskr_threads_deletion_acks` | `ratatoskr_events` | `evt.knowledge.deletion.acknowledged.v1` | 30 s | -1 | `THREADS` |
| `ratatoskr_extractor_render_awaits` | `ratatoskr_events` | `evt.content.render.>` | 30 s, no acks, deliver new | -1 | `EXTRACTOR` |
| `ratatoskr_sites_release_builds` | `ratatoskr_commands` | `cmd.sites.release.build_requested.v1` | 300 s | -1 | `SITES` |
| `ratatoskr_sites_note_changes` | `ratatoskr_events` | `evt.notes.file.changed.v1` | 120 s | -1 | `SITES` |
| `ratatoskr_sites_vault_disconnections` | `ratatoskr_events` | `evt.notes.vault.disconnected.v1` | 30 s | -1 | `SITES` |
| `ratatoskr_sites_approvals` | `ratatoskr_events` | `evt.platform.site_approval.changed.v1` | 30 s | -1 | `SITES` |

The five `*_deletion_acks` durables (XR-021 R5-11) carry Knowledge's acknowledgement of a deletion fact. `ratatoskr_events` drops its oldest message at 7 days or 1 GiB, so a tombstone that Knowledge did not consume in time would be lost silently, and the producer marks it published at the PubAck. Knowledge therefore publishes `evt.knowledge.deletion.acknowledged.v1` (only `KNOWLEDGE` may), each of the five producers reads it on a cursor of its own and re-sends its deletion fact until the acknowledgement for it arrives. Every producer sees every acknowledgement: event ids, tenant references and a subject reference, no content. An acknowledgement that names no row of the reader is acknowledged and ignored.

The durable `ratatoskr_telegram_notifications` is provisioned by Edge and consumed by the Telegram dispatcher, and only `EDGE`, `KNOWLEDGE`, `SITES`, `VAULT`, `X`, `THREADS`, `GITHUB` and `CHANNEL_DIGESTS` may publish `evt.platform.notification.raised.v1`. A dispatcher that is ready and idle with zero pending messages is healthy: it means that no service raised a notification. Another producer needs its own publish grant in `ratatoskr.conf`.

`platform_schedule_registration` (filter `cmd.platform.schedule.registration_requested.v1`),
`platform_stream_erasure` (filter `cmd.platform.stream_erasure.requested.v1`, explicit
acknowledgements, 30 s, unlimited redelivery, XR-021 R5-12) and
`platform_notes_conflict_projection` (filter `evt.notes.conflict.>`, the same shape, OBS-024) are
created by Edge's own consumers when it starts, so they are not in the fixed table. The third one
records each conflict that notes raises or resolves as a result reference
(`notes_conflict:<id>`) of the `notes.file.write` operation that the event names. The second one erases single messages from
`ratatoskr_events` at the request of `CHATGPT` or `CLAUDE`: the command names an owner and stream
sequences, and Edge erases a sequence only when its subject is one of the seven content-bearing
`evt.ai_archive.*` subjects (never the tombstone), its envelope names the requesting producer as
`producer` and the named owner as `tenant_id`. Every other sequence is counted as refused and left
alone, and a sequence that no longer exists is counted as missing. Edge writes one audit row per
command with the three counts and no content.

The KV bucket `browser_worker_completions` (keys expire after 24 hours, direct get allowed) is
created by Edge and owned by `EXTRACTOR_BROWSER_WORKER`, which opens it with three grants:
`$JS.API.STREAM.INFO.KV_browser_worker_completions`,
`$JS.API.DIRECT.GET.KV_browser_worker_completions.>` and `$KV.browser_worker_completions.>`. The
real-broker matrix proves those three are enough for the client the binaries link. If a client
upgrade needs another KV subject, add exactly that subject and never `$JS.API.>`.

## Message size

`ratatoskr.conf` sets `max_payload: 8MB` (8388608 bytes) at the top level, up from the 1 MiB server
default. ChatGPT and Claude embed whole conversations in `ai_archive.conversation.*` envelopes and the
extractor publishes the whole Document inline, so under the default a large item was refused on every
attempt. JetStream stream limits are unchanged: neither stream sets a per-message size, so a message
the broker accepts is a message a stream stores. A publisher whose serialized envelope is larger than
the connected server's `max_payload` treats it as permanently undeliverable instead of retrying.
`crates/eventing/tests/deployed_max_payload.rs` asserts the line without Docker, and
`deployed_nats_config.rs::x_identity_publishes_a_four_mebibyte_envelope` publishes 4 MiB through the
rendered deployed file on a real broker.

## Inbox prefixes

A JetStream client receives stream info, consumer info and every fetched message on its own inbox,
and NATS delivers a reply to every subscription that matches the reply subject. A shared `_INBOX.>`
grant would therefore let a compromised service (X, Instagram, Threads, ChatGPT and Claude parse
hostile content) read the deliveries of every other service. Each non-Edge identity is confined to
one prefix, `_INBOX_` followed by its name in lower case with the underscores kept, and subscribes to
`<prefix>.>` and nothing else. Edge keeps `_INBOX.>`: it creates and administers, and is the trusted
side. NATS compares whole tokens, so `_INBOX_x.>` does not match `_INBOX.>`.

| Identity | Inbox prefix |
|---|---|
| `TELEGRAM` | `_INBOX_telegram` |
| `CHATGPT` | `_INBOX_chatgpt` |
| `CLAUDE` | `_INBOX_claude` |
| `X` | `_INBOX_x` |
| `INSTAGRAM` | `_INBOX_instagram` |
| `THREADS` | `_INBOX_threads` |
| `EXTRACTOR` | `_INBOX_extractor` |
| `EXTRACTOR_BROWSER_WORKER` | `_INBOX_extractor_browser_worker` |
| `KNOWLEDGE` | `_INBOX_knowledge` |
| `GITHUB` | `_INBOX_github` |
| `VAULT` | `_INBOX_vault` |
| `CHANNEL_DIGESTS` | `_INBOX_channel_digests` |
| `NOTES` | `_INBOX_notes` |
| `SITES` | `_INBOX_sites` |

Every service MUST open each of its NATS connections with
`async_nats::ConnectOptions::custom_inbox_prefix("<its prefix>")`. A service that does not keeps the
default `_INBOX` prefix, the broker refuses the subscription to it, and every JetStream request the
service makes times out ("didn't receive ack in time", or a consumer lookup that never answers). The
refusal is visible only in the client's event callback (`Permissions Violation for Subscription to
"_INBOX.>"`) and as `Subscription Violation` in the server log. Because of this, a service built
before this ACL cannot talk to a broker running it: deploy one snapshot together.

## Rollout order

Services fail startup, and systemd restarts them, until Edge has provisioned their durable. On a
fresh broker, and whenever this file changes:

1. Generate the seeds, put each public key into `ratatoskr.conf` and reload NATS
   (`nats-server --signal reload`). The extractor's old broad stanza is replaced in the same reload.
2. Restart Edge. It creates or verifies both streams, every durable and the bucket.
3. Start everything else: the extractor and its browser worker, Knowledge, channel-digests, GitHub,
   Vault, the social services, the AI archive importers, notes and sites. Start notes before
   Knowledge and sites, so that both find note events to read (OBS-023, SITE-025).

In short: reload NATS, restart Edge, then start the services. Stop in the reverse order. Never
delete a provisioned durable to roll back: its cursor is the delivery state.

## Known residual risk

`evt.platform.operation.reported.v1` is one shared subject and the receiver trusts the envelope's
`producer` field, so the identities allowed to publish it (`EXTRACTOR`, `X`, `INSTAGRAM`,
`THREADS`, `CHANNEL_DIGESTS`, `GITHUB`, `NOTES`, `SITES` and `KNOWLEDGE`) can forge a report for each other, and `X` can read every
tenant's operation-report metadata through `ratatoskr_x_extractor_reports`. Per-producer report
subjects would need a contract change.

The same holds for `cmd.platform.schedule.registration_requested.v1`: `CHANNEL_DIGESTS` and `GITHUB` may both publish it, so each can register, change or stop a schedule in the name of the other.

Every producer of a deletion fact (`CHATGPT`, `CLAUDE`, `X`, `INSTAGRAM` and `THREADS`) reads every tenant's deletion acknowledgement through its `*_deletion_acks` durable: event ids, tenant references and a subject reference, no content (XR-021 R5-11).

A compromised `CHATGPT` or `CLAUDE` identity can still publish forged facts, and since XR-021 R5-12 it can also ask Edge to erase stream messages, but only messages that carry its own producer name and the tenant it names: Edge reads each sequence, erases it only when the stored envelope matches, and counts anything else as refused. No stanza other than `EDGE` holds a publish allow starting with `$JS.API.STREAM.` (the browser worker's read of its own bucket, `$JS.API.STREAM.INFO.KV_browser_worker_completions`, is the one read-only exception and cannot touch a message).

## A refusal is silent

A denied subscribe is the same kind of silence: the client call succeeds and the server reports the
violation to the connection's event callback and to its own log, naming the subject.

A denied publish is never answered, so a client reports "didn't receive ack in time" and the
outbox records "the message was not acknowledged by the bus", the same text a down broker
produces. The server log is the only place that says which: look for a `Publish Violation` naming
the subject and the identity.

## Generating it

An nkey pair, not a `.creds` file — the reasoning is in `ratatoskr.conf`. Either tool produces one,
and both ship an `arm64` binary:

```bash
# nk, from github.com/nats-io/nkeys
nk -gen user -pubout
# nsc, from github.com/nats-io/nsc
nsc generate nkey --user
```

Both print two lines. The one starting with `U` is the **public** key: it goes into
`ratatoskr.conf`, in the repository, and is not a secret. The one starting with `SU` is the
**seed**: it is the credential.

```bash
sudo install -d -m 0750 -o root -g ratatoskr /etc/ratatoskr
printf '%s' 'SU...' | sudo tee /etc/ratatoskr/edge.nkey > /dev/null
sudo chown root:ratatoskr-edge /etc/ratatoskr/edge.nkey
sudo chmod 0640 /etc/ratatoskr/edge.nkey
```

`ratatoskr-edge` there is the role's OWN group, which exists only if the users were created with
`--user-group` (`deploy/README.md` step 1). It is also what the unit must name in `Group=`: systemd
sets the primary group and does not add the user's other memberships, so a unit that says
`Group=ratatoskr` produces a process that cannot read this file. That is not hypothetical — it is
how milestone 10's first start failed, with "the bus credential could not be read".

Generate all fifteen seeds in one loop (the names are the seed file names of the table above),
then install each one as shown above with its own service group:

```bash
for identity in edge telegram chatgpt claude x instagram threads extractor \
                extractor-browser-worker knowledge github vault channel-digests notes sites; do
  nk -gen user -pubout > "$identity.pair"   # first line SU... (seed), second line U... (public)
  sed -n 1p "$identity.pair" > "$identity.nkey"
  printf '%s  %s\n' "$identity" "$(sed -n 2p "$identity.pair")"
done
```

The AI archive services point `RATATOSKR__RECEIPT__EVENT_BUS_NKEY_SEED_PATH` at
`/etc/ratatoskr/chatgpt.nkey` and `/etc/ratatoskr/claude.nkey` respectively, and name the broker
with `RATATOSKR__RECEIPT__EVENT_BUS_URL`. The Telegram dispatcher points
`RATATOSKR__NOTIFICATION_BUS__CREDENTIALS_FILE` at its seed, which is installed as:

```bash
sudo install -m 0640 -o root -g ratatoskr-telegram-dispatcher \
  /path/to/generated-telegram-seed /etc/ratatoskr/telegram.nkey
```

For tests and CI there is a tool that does this to a throwaway copy. `render-nats-config` reads
`ratatoskr.conf`, replaces every placeholder with a freshly generated user key, and writes the
result and one `<identity>.nkey` seed per identity (mode 0644, because the consumers are
throwaway containers) into a directory:

```bash
cargo run --locked -p platform-nats-profile --bin render-nats-config -- \
  deploy/nats/ratatoskr.conf "$RUNNER_TEMP/nats"
```

It is dev tooling; nothing in production depends on it, and the unrendered file is what is
deployed (`nats-server -t` refuses it with "Not a valid public nkey for a user" until the
placeholders are replaced).

Put only each public `U...` key in `ratatoskr.conf`, replacing its matching
`UREPLACE_ME_WITH_THE_PUBLIC_NKEY_OF_RATATOSKR_*` token before reloading NATS. The seed stays
outside Git and is referenced only by the owning service's NKey seed-path setting.

The seed never appears in the environment, in a URL or in a log line: the unit names its **path**,
startup rule V16 refuses a relative path or a missing file, and `NatsPublisher::connect_with_nkey`
reads it once and hands it straight to the client. Startup rule V13 refuses a
`RATATOSKR__BUS__URL` that carries user information, so there is no second place to put it.

## Rotating an NKey

1. Generate a new pair.
2. Add the new public nkey to `ratatoskr.conf` as a **second** user with exactly the old user's
   permissions.
3. `nats-server --signal reload` — the server accepts both.
4. Atomically replace the owning role's seed file and restart only that role. For Telegram:

   ```bash
   sudo install -m 0640 -o root -g ratatoskr-telegram-dispatcher \
     /path/to/new-telegram-seed /etc/ratatoskr/telegram.nkey.new
   sudo mv /etc/ratatoskr/telegram.nkey.new /etc/ratatoskr/telegram.nkey
   sudo systemctl restart ratatoskr-telegram-dispatcher
   curl --fail --silent http://127.0.0.1:9468/health/ready
   ```

5. Remove the old user from `ratatoskr.conf` and reload again.

Steps 2 and 5 are separate reloads on purpose: with one user removed in the same change, a restart
that fails leaves the deployment with no working credential.

## Streams

Declared by `ratatoskr-edge` at startup, from `platform_eventing::stream`, so the names here are
that module's constants and not a second copy of them:

| Stream | Subjects | When full | Retention |
|---|---|---|---|
| `ratatoskr_commands` | `cmd.>` | **refuse the publish** — the outbox is the durable copy and a refusal becomes a visible retry | 1 GiB / 7 days |
| `ratatoskr_events` | `evt.>` | drop the oldest — an event is a fact its producer already recorded | 1 GiB / 7 days |

The durable consumers on both streams are the table under "Fixed durables and the completion
bucket" above.

## Provisioning and inspection for Telegram

Provision in this order so the least-privilege Telegram process never needs topology authority:

1. Generate `telegram.nkey`, install its seed at `/etc/ratatoskr/telegram.nkey`, replace the
   Telegram public-key placeholder in `ratatoskr.conf`, and validate the candidate configuration.
2. Reload NATS so the new public identity is accepted.
3. Restart Edge. It creates or verifies `ratatoskr_events`, `ratatoskr_telegram_notifications` and
   every other fixed durable; a mismatch makes Edge refuse startup without modifying the
   existing durable.
4. Inspect the durable with Edge's operator credential before starting Telegram:

   ```bash
   nats --server nats://127.0.0.1:4222 --nkey /etc/ratatoskr/edge.nkey \
     consumer info ratatoskr_events ratatoskr_telegram_notifications
   ```

   Confirm `Filter Subject: evt.platform.notification.raised.v1`, explicit acknowledgements, and
   pull delivery. Then start `ratatoskr-telegram-dispatcher` and check its private readiness port.
   On a new broker the durable shows zero pending and zero delivered messages, and the dispatcher stays ready and idle until a service raises a notification.

   ```bash
   sudo systemctl start ratatoskr-telegram-dispatcher
   curl --fail --silent http://127.0.0.1:9468/health/ready
   ```

Rollback stops the dispatcher first and preserves the durable cursor:

```bash
sudo systemctl stop ratatoskr-telegram-dispatcher
```

Restore the prior Telegram binary/configuration and public-key stanza, reload NATS, and restart the
prior dispatcher only after Edge and the consumer inspection are healthy. Do not delete or recreate
`ratatoskr_telegram_notifications`: that discards its delivery cursor and can replay or skip work.

**A stream that already exists is not reconciled.** `get_or_create_stream` returns the existing one
and says nothing about the difference, so a stream created once from the client's defaults keeps
`max_bytes: -1` and `DiscardPolicy::Old` forever while every later deployment reports success and
changes nothing. `platform_eventing::stream::ensure` computes the difference instead and edge logs
it at WARN, naming each differing field. Fixing it is an operator action against the broker, not a
redeploy:

```bash
nats stream rm ratatoskr_commands -f   # then restart ratatoskr-edge, which recreates it correctly
```

Removing a command stream discards whatever it held. The outbox rows are the durable copy, so the
commands come back — but only those the relay has not yet marked published.
