//! The `ratatoskr-edge` deployable.
//!
//! Milestones 1 to 7: typed configuration, telemetry, the operator listener, the public API, the
//! outbox publisher, the operation-event consumer and the capability document.
//!
//! It also owns the schema. `ratatoskr-ingest` reads two of the schemas and applies none of
//! them (`ARCHITECTURE.md` S18: separate, least-privilege database roles), so this is the one
//! process that prepares a database.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use jiff::SignedDuration;
use platform_core::RuntimeRole;
use platform_core::config::{PlatformConfig, RetentionConfig};
use platform_eventing::stream_erasure::StreamErasureHandler;
use platform_eventing::{
    AI_ARCHIVE_REPORT_CONSUMERS, COMMAND_STREAM, EDGE_PROJECTION_CONSUMER, NatsPublisher,
    StreamSpec, ensure_fixed_topology, pump,
};
use platform_http::{RuntimeState, Serving};
use platform_operations::ProgressProjection;
use platform_persistence::Database;
use platform_public_api::archives;
use platform_scheduling::RegistrationHandler;
use sqlx::PgPool;

const ROLE: RuntimeRole = RuntimeRole::Edge;

/// The audience a session must carry to authenticate here.
///
/// Fixed by the binary, not read from configuration: an operator who could retarget the audience
/// could make a token minted for another surface valid at this one.
const AUDIENCE: &str = "edge";

/// How often the publisher looks for due outbox rows.
///
/// `ARCHITECTURE.md` S8.2 expresses backoff by moving a row's next attempt forward, so this is only
/// how often the queue is inspected, not how fast a failed message is retried.
///
/// One second, raised from 250 ms with the deployment profile. The four-fold reduction is not the
/// point — the point is that this loop runs forever on four shared cores next to `PostgreSQL`, NATS
/// and a metrics stack, and a quarter-second poll of an empty queue is the shape of default that
/// `AGENTS.md` calls a bug on this host. What it costs is up to a second of latency between
/// accepting a capture and putting it on the bus, on a path whose whole contract is that the API
/// acknowledges durable ACCEPTANCE and not completion.
const PUMP_INTERVAL: Duration = Duration::from_secs(1);

/// How many rows one pass claims. A bound, so one slow broker cannot make one pass unbounded.
const PUMP_BATCH: i64 = 64;

/// How often the gauges that are properties of a SET rather than of an event are sampled.
///
/// Fifteen seconds, which is the scrape interval `deploy/monitoring/promscrape.ratatoskr.yml`
/// configures. Sampling faster produces points nobody reads; sampling slower produces a scrape that
/// reads the same point twice and a graph that steps.
///
/// Each tick runs three aggregates. They are the only reason this loop exists: a queue depth, an
/// operation age and a capability are not knowable from any single write, so publishing them from
/// the write path would put a full scan on a request to keep a gauge fresh between scrapes.
const OBSERVE_INTERVAL: Duration = Duration::from_secs(15);

/// How often the retention sweep runs.
///
/// Hourly. Every window it enforces is measured in days, so a sweep an hour late is invisible; what
/// the interval really bounds is how much a table can grow between two chances to shrink it, and an
/// hour of the fastest producer here is a few thousand rows.
const RETENTION_INTERVAL: Duration = Duration::from_hours(1);

/// How often the stale-operation reaper runs (ADR-0014).
///
/// One minute. The window it enforces defaults to a day, so a pass sixty seconds late moves the
/// worst-case detection age by under a tenth of a percent; what the interval really bounds is how
/// long a client polling `GET /v1/operations/{id}` can see an operation that will never advance
/// after its truthfulness has already lapsed.
const RECONCILE_INTERVAL: Duration = Duration::from_mins(1);

/// How many operations one reaper pass may terminate.
///
/// A bound rather than a target — the same reason [`RETENTION_BATCH`] and the pump's batch are
/// bounds. An operation is terminated in one short transaction, so a hundred per minute drains any
/// backlog this deployment can produce without ever holding a lock set worth naming.
const RECONCILE_BATCH: i64 = 100;

/// How many rows one sweep removes from one table.
///
/// A bound rather than a target. An unbounded `delete` against a table nobody has pruned since the
/// deployment started takes a lock proportional to the neglect, on a database three services share.
/// A backlog therefore drains over successive hours; the sweep logs what it removed, so a count
/// pinned at this number is the signal that it is still draining.
const RETENTION_BATCH: i64 = 10_000;

/// How often the bus connection state is copied into readiness.
///
/// Five seconds, matching the database prober. The read itself is free — `async-nats` tracks its
/// own connection and this asks it — so the interval is chosen to bound how stale `/health/ready`
/// can be, not to bound cost.
const BUS_PROBE_INTERVAL: Duration = Duration::from_secs(5);

/// Edge's contribution to its public listener.
struct EdgeRoutes;

impl platform_http::PublicRoutes for EdgeRoutes {
    /// Connect, apply the schema, build the routes, and start the two background loops.
    ///
    /// Refusing to start without a database is deliberate: every route this binary serves reads or
    /// writes one, and a process that started anyway would report itself ready and then fail every
    /// request. The bus is treated the same way — the outbox is the durable half, but a publisher
    /// that cannot reach the broker means commands accumulate silently, which is worse to discover
    /// later than at startup.
    async fn build(
        self,
        config: &PlatformConfig,
        health: &Arc<RuntimeState>,
    ) -> Result<Serving, String> {
        let Some(database) = config.database.as_ref() else {
            return Err(
                "ratatoskr-edge serves the public API and requires RATATOSKR__DATABASE__URL"
                    .to_owned(),
            );
        };

        let database = Database::connect(database)
            .await
            .map_err(|error| format!("the database could not be reached: {error}"))?;
        database
            .apply_schema()
            .await
            .map_err(|error| format!("the schema could not be applied: {error}"))?;

        // A missing bus is fatal, exactly as a missing database is. It was a warning until
        // milestone 7's survey pointed out what that bought: edge came up healthy, reported
        // `content.submit` unavailable through `/v1/capabilities`, and piled every accepted capture
        // into `operations.outbox` forever with no publisher and no alert — a silently useless
        // service that passes its own readiness check. Refusing to start is the same answer this
        // file already gives to a missing database twenty lines above, and for the same reason.
        let Some(bus) = config.bus.as_ref() else {
            return Err(
                "ratatoskr-edge publishes the outbox and consumes operation events, and requires \
                 RATATOSKR__BUS__URL"
                    .to_owned(),
            );
        };
        // An anonymous connection is legal and is what `compose.yaml` serves; a deployment sets
        // `RATATOSKR__BUS__NKEY_SEED_PATH` so that this process may publish `cmd.>` and consume
        // `evt.>` and nothing else (`deploy/nats/ratatoskr.conf`). Rule V16 has already checked the
        // file is there, so reaching the error path here means it went away between validation and
        // now.
        let publisher = match bus.nkey_seed_path.as_deref() {
            Some(seed) => NatsPublisher::connect_with_nkey(bus.url.as_str(), seed).await,
            None => NatsPublisher::connect(bus.url.as_str()).await,
        }
        .map_err(|error| format!("the bus could not be reached: {error}"))?;
        ensure_fixed_bus_topology(&publisher).await?;
        let mut state = platform_public_api::ApiState::new(
            database.clone(),
            AUDIENCE,
            Arc::clone(health),
            // Always true now that a bus is required to start. Kept as a parameter rather than
            // folded away because `ApiState` is also built by tests that exercise the
            // bus-less capability document, and because it is the honest shape of the question
            // `GET /v1/capabilities` asks.
            true,
        );
        configure_state(&mut state, config)?;
        let archive_enabled = ["chatgpt", "claude"]
            .iter()
            .any(|provider| state.gateway.has_archive_receiver(provider));
        let staging = archives::staging::StagingSettings {
            root: config.archive_staging.root.clone(),
            max_archive_bytes: config.archive_staging.max_archive_bytes,
            interval: Duration::from_secs(config.archive_staging.sweep_interval_seconds),
            limits: archives::reaper::SweepLimits::default(),
        };
        if archive_enabled {
            health.set_archive_staging_ready(
                archives::staging::staging_is_ready(
                    &staging.root,
                    staging.max_archive_bytes,
                    &archives::staging::volume_free_bytes,
                )
                .await,
            );
        }
        for provider in ["chatgpt", "claude"] {
            if state.gateway.has_archive_receiver(provider) {
                health.set_archive_receipt_ready(provider, false);
                health.set_archive_report_ready(provider, true);
            }
        }

        // Shared with the observer rather than moved into the router, so the capability gauges are
        // computed from the SAME state the route reports (ADR-0008: one source for that fact, or
        // the two disagree and one of them is wrong).
        let state = Arc::new(state);
        let mut tasks = vec![
            spawn_publisher(database.pool().clone(), publisher.clone()),
            spawn_projection(database.pool().clone(), publisher.clone(), &state),
            spawn_archive_projections(
                database.pool().clone(),
                publisher.clone(),
                Arc::clone(health),
            ),
            spawn_schedule_registration(
                database.pool().clone(),
                publisher.clone(),
                RegistrationHandler::new(config.scheduling.allowed_registrars.clone()),
            ),
            spawn_stream_erasure(database.pool().clone(), publisher.clone()),
            spawn_bus_prober(publisher.clone(), Arc::clone(health)),
            spawn_observer(
                database.pool().clone(),
                publisher.clone(),
                Arc::clone(&state),
            ),
            spawn_retention(database.pool().clone(), config.retention.clone()),
            spawn_reconciler(
                database.pool().clone(),
                config.operations.stale_after_seconds,
            ),
        ];
        // The reaper and the periodic staging readiness exist only where archives can arrive: a
        // deployment with no receiver never writes under the root, so there is nothing to reap.
        if archive_enabled {
            tasks.push(tokio::spawn(archives::staging::run(
                database.pool().clone(),
                Arc::clone(health),
                staging,
                archives::staging::volume_free_bytes,
            )));
        }

        Ok(Serving {
            routes: platform_public_api::routes(state),
            database: Some(database),
            tasks,
        })
    }
}

/// Copy the configuration into the API state: the assertion key, the OAuth completion URL, the
/// web origin, the per-actor allowance, the gateway, the staging root and ceiling, and the channel-digests client.
fn configure_state(
    state: &mut platform_public_api::ApiState,
    config: &PlatformConfig,
) -> Result<(), String> {
    // Decoded once, here, rather than on every request. Rule V14 already refused a key that is
    // not 32 bytes, so this cannot fail on a configuration the process started with — and if it
    // somehow did, refusing to start is right: a route that verifies nothing would accept
    // nothing, silently, for the life of the deployment.
    if let Some(key) = config.identity.assertion_key.as_deref() {
        let decoded = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, key)
            .map_err(|error| format!("the assertion key could not be decoded: {error}"))?;
        state.assertion_key = Some(decoded);
    }
    state
        .oauth_completion_url
        .clone_from(&config.identity.oauth_completion_url);
    state.web_origin = config
        .identity
        .web_origin
        .as_ref()
        .map(|origin| origin.origin().ascii_serialization());
    if let (Some(rp_id), Some(origin)) =
        (&config.identity.passkey_rp_id, &config.identity.web_origin)
    {
        state.passkeys = Some(Arc::new(
            platform_identity::passkey::RelyingParty::new(rp_id, origin)
                .map_err(|error| format!("the passkey relying party is not usable: {error}"))?,
        ));
    }
    // The constructor's default exists so a test can build a state without a configuration; a
    // deployment states its own allowance, and rule V18 has already refused a zero.
    if let Some(public) = config.public.as_ref() {
        state.actor_limit = Arc::new(platform_http::ActorLimiter::new(
            public.actor_requests_per_minute,
        ));
    }
    state.gateway = platform_public_api::gateway::Gateway::from_config(&config.gateway);
    state.sites_gateway_peer = config.sites.gateway_peer;
    // ADR-0017: a site route without a class has no decided caller, so Edge does not start.
    platform_public_api::sites::check_routes(platform_public_api::sites::ROUTES)?;
    state.archive_staging_root = Arc::new(config.archive_staging.root.clone());
    state.archive_max_bytes = config.archive_staging.max_archive_bytes;
    state.channel_digests = config.channel_digests.as_ref().map(|digests| {
        Arc::new(
            platform_public_api::channel_digests::ChannelDigestsClient::new(
                digests.listener,
                digests.service_secret.clone(),
            ),
        )
    });
    Ok(())
}

async fn ensure_fixed_bus_topology(publisher: &NatsPublisher) -> Result<(), String> {
    // The names and limits are stated once in `platform_eventing::stream`, so this process, the
    // NATS permission file, and the operator commands cannot disagree about them.
    let command_stream = StreamSpec::command_stream();
    let state = publisher
        .ensure_stream(&command_stream)
        .await
        .map_err(|error| format!("the command stream could not be declared: {error}"))?;
    // Existing streams are deliberately reported, not reconciled: changing or deleting one is an
    // operator action because it can discard work or change retention.
    if let platform_eventing::StreamState::Existing { mismatches } = state
        && !mismatches.is_empty()
    {
        tracing::warn!(
            stream = COMMAND_STREAM,
            mismatches = ?mismatches,
            "the command stream on the broker was created with different limits and was NOT \
             reconciled; update or delete it on the broker"
        );
    }

    let event_stream = StreamSpec::event_stream();
    let event_state = publisher
        .ensure_stream(&event_stream)
        .await
        .map_err(|error| format!("the event stream could not be declared: {error}"))?;
    if let platform_eventing::StreamState::Existing { mismatches } = event_state
        && !mismatches.is_empty()
    {
        tracing::warn!(
            stream = platform_eventing::EVENT_STREAM,
            mismatches = ?mismatches,
            "the event stream on the broker was created with different limits and was NOT reconciled"
        );
    }

    // Both streams exist, so every durable and the browser-worker completion bucket can be created
    // in one place. A service verifies its durable at startup and never creates it (CONTRACTS.md
    // S02 rule 6), so a durable missing here is a service that never becomes ready, and a durable
    // that differs from its spec stops this process rather than being modified.
    ensure_fixed_topology(publisher.context())
        .await
        .map_err(|error| {
            format!("the fixed consumers and KV bucket could not be declared: {error}")
        })
}

/// Move due outbox rows onto the bus, forever.
fn spawn_publisher(pool: PgPool, publisher: NatsPublisher) -> tokio::task::JoinHandle<()> {
    let name = format!("edge-{}", uuid::Uuid::now_v7());
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(PUMP_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match pump::run_once(&pool, &publisher, &name, PUMP_BATCH, jiff::Timestamp::now()).await
            {
                Ok(report) if report.claimed > 0 => {
                    tracing::debug!(
                        published = report.published,
                        failed = report.failed,
                        dead_lettered = report.dead_lettered,
                        "outbox pass",
                    );
                }
                Ok(_) => {}
                // Claiming failed, which means the database did. The readiness prober is what
                // reports that; this loop simply tries again on the next tick.
                Err(error) => tracing::warn!(%error, "an outbox pass failed"),
            }
        }
    })
}

/// Copy the bus connection state into readiness, forever.
///
/// A separate loop from the observer because it answers a different question and at a different
/// cadence: this one is a free read that keeps `/health/ready` honest, and the observer runs
/// aggregates against the database.
///
/// Like the database check, a failing bus check is REPORTED and does not by itself make the process
/// unready — `RuntimeState::is_ready` is startup and drain. That is the existing convention rather
/// than a new decision: a dependency that flaps would otherwise flap the readiness of a process
/// that is still accepting work correctly, because the outbox is the durable half and a capture is
/// accepted with the broker down.
fn spawn_bus_prober(
    publisher: NatsPublisher,
    health: Arc<RuntimeState>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(BUS_PROBE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            health.set_bus_reachable(publisher.is_connected());
        }
    })
}

/// Sample the gauges that are properties of a set, forever.
///
/// Every failure here is logged and the tick continues. A sample that could not be taken is a gap
/// in a series; stopping the loop because one aggregate failed would turn that gap into a
/// permanent silence, which reads on a dashboard exactly like a healthy zero.
fn spawn_observer(
    pool: PgPool,
    bus: NatsPublisher,
    state: Arc<platform_public_api::ApiState>,
) -> tokio::task::JoinHandle<()> {
    let durables = platform_eventing::sampled_consumers();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(OBSERVE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let now = jiff::Timestamp::now();
            platform_public_api::capabilities::sample(&state);
            state.gateway.refresh_capabilities().await;
            for provider in ["chatgpt", "claude"] {
                if state.gateway.has_archive_receiver(provider) {
                    state.health.set_archive_receipt_ready(
                        provider,
                        state.gateway.archive_receiver_available(provider).await,
                    );
                }
            }
            if let Err(error) = platform_eventing::observe::sample(&pool, now).await {
                tracing::warn!(%error, "the outbox and inbox gauges could not be sampled");
            }
            if let Err(error) = platform_operations::sample(&pool, now).await {
                tracing::warn!(%error, "the operation gauges could not be sampled");
            }
            // Consumer lag and stream state (R5-13). The sampler logs its own failures and keeps
            // the last value, so there is nothing to handle here.
            platform_eventing::observe::sample_bus(bus.context(), &durables, now).await;
        }
    })
}

/// Terminate the operations nobody has advanced in their window, forever.
///
/// It runs here for the reason every other loop does: `ratatoskr-edge` is the process that owns
/// the database (ADR-0013), and the reaper writes to `operations.operations` — platform data no
/// second process may touch. ADR-0014 records why this is an edge task and not a
/// scheduler-published command.
fn spawn_reconciler(pool: PgPool, stale_after_seconds: u64) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Saturating rather than panicking: V19 bounds the value, but this loop outlives any
        // single validation run, and arithmetic on a u64 cannot be allowed to take the process
        // down from inside a background task nobody is watching.
        let window =
            jiff::SignedDuration::from_secs(i64::try_from(stale_after_seconds).unwrap_or(i64::MAX));
        let mut ticker = tokio::time::interval(RECONCILE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match platform_operations::reconcile::run_once(
                &pool,
                window,
                RECONCILE_BATCH,
                jiff::Timestamp::now(),
            )
            .await
            {
                Ok(report) if report.reconciled > 0 || report.skipped > 0 => {
                    tracing::info!(
                        reconciled = report.reconciled,
                        skipped = report.skipped,
                        "stale-operation pass",
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "a stale-operation pass failed");
                }
            }
        }
    })
}

/// Delete what the retention windows say may go, forever.
///
/// It runs here for the same reason the publisher does: `ratatoskr-edge` is the process that owns
/// the database (ADR-0013), and a sweep in each of three processes would be three services deleting
/// each other's rows on three schedules.
///
/// **`operations.operations` is deliberately untouched.** Everything this removes is a record the
/// SYSTEM wrote for its own correctness — a deduplication marker, a delivered message, a security
/// decision, an occurrence — and removing one changes nothing a person can see. Operation history
/// is the opposite: it is what a user reads at `GET /v1/operations/{id}`, so how long it is kept is
/// a product decision with somebody on the other end of it, and no milestone owns that decision.
/// `DEVELOPMENT.md` records it as open rather than leaving it to be discovered.
///
/// A failure in one table does not stop the others. They are independent windows over independent
/// tables, and a sweep that abandoned the rest because the audit table was locked would let four
/// tables grow to fix one.
fn spawn_retention(pool: PgPool, windows: RetentionConfig) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(RETENTION_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            sweep(&pool, &windows).await;
        }
    })
}

/// One retention pass. Split out so the loop above stays readable and this stays testable by eye.
async fn sweep(pool: &PgPool, windows: &RetentionConfig) {
    let now = jiff::Timestamp::now();
    // Saturating and never panicking: a window an operator set to something absurd produces an
    // instant at the edge of the representable range, which deletes nothing, rather than an
    // arithmetic panic inside a background loop nobody is watching.
    let before = |days: u64| {
        now.saturating_sub(SignedDuration::from_hours(
            24_i64.saturating_mul(i64::try_from(days).unwrap_or(i64::MAX / 24)),
        ))
        .unwrap_or(jiff::Timestamp::MIN)
    };

    // Two of these need no window at all: both tables carry their own expiry, written by whoever
    // created the row, so "expired" is a fact rather than a policy.
    let idempotency = platform_idempotency::collect_expired(pool, now)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "the idempotency ledger could not be collected");
            0
        });
    let relays = platform_identity::relay::collect_expired(pool, now)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "the OAuth relays could not be collected");
            0
        });

    let inbox = platform_eventing::Inbox::collect_processed(
        pool,
        before(windows.inbox_days),
        RETENTION_BATCH,
    )
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(%error, "the inbox could not be collected");
        0
    });
    let outbox = platform_eventing::Outbox::collect_published(
        pool,
        before(windows.outbox_days),
        RETENTION_BATCH,
    )
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(%error, "the outbox could not be collected");
        0
    });
    let audit =
        platform_identity::audit::collect_before(pool, before(windows.audit_days), RETENTION_BATCH)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "the audit trail could not be collected");
                0
            });
    let occurrences = platform_scheduling::collect_occurrences_before(
        pool,
        before(windows.schedule_occurrence_days),
        RETENTION_BATCH,
    )
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(%error, "the schedule occurrences could not be collected");
        0
    });

    let removed = idempotency + relays + inbox + outbox + audit + occurrences;
    if removed > 0 {
        tracing::info!(
            idempotency,
            relays,
            inbox,
            outbox,
            audit,
            occurrences,
            "retention sweep",
        );
    }
}

/// Apply inbound progress events, and the conflict events of notes (OBS-024), to the operation
/// projection, and the site events (SITE-027) to the site event stream, forever. The conflict and
/// site event durables are created by their consumers, like `platform_schedule_registration`.
fn spawn_projection(
    pool: PgPool,
    publisher: NatsPublisher,
    state: &platform_public_api::ApiState,
) -> tokio::task::JoinHandle<()> {
    use platform_public_api::site_events::{
        SITE_EVENTS_CONSUMER, SITE_EVENTS_SUBJECTS, SiteEditConflicts, SiteEditReports,
        SiteEventProjection,
    };
    let site_events = SiteEventProjection {
        hub: Arc::clone(&state.site_events),
    };
    // The two projections of operations also send the edit events of a site (SITE-027).
    let reports_projection = SiteEditReports {
        hub: Arc::clone(&state.site_events),
    };
    let conflicts_projection = SiteEditConflicts {
        hub: Arc::clone(&state.site_events),
    };
    tokio::spawn(async move {
        let events = StreamSpec::event_stream();
        let reports = platform_eventing::consumer::run(
            publisher.context(),
            &events,
            EDGE_PROJECTION_CONSUMER,
            "evt.platform.operation.reported.v1",
            &pool,
            &reports_projection,
            std::future::pending::<()>(),
        );
        let conflicts = platform_eventing::consumer::run(
            publisher.context(),
            &events,
            platform_eventing::NOTES_CONFLICT_CONSUMER,
            platform_eventing::NOTES_CONFLICT_SUBJECTS,
            &pool,
            &conflicts_projection,
            std::future::pending::<()>(),
        );
        let sites = platform_eventing::consumer::run_filters(
            publisher.context(),
            &events,
            SITE_EVENTS_CONSUMER,
            &SITE_EVENTS_SUBJECTS,
            &pool,
            &site_events,
            std::future::pending::<()>(),
        );
        let (reports, conflicts, sites) = tokio::join!(reports, conflicts, sites);
        if let Err(error) = reports {
            tracing::error!(%error, "the operation-event consumer stopped");
        }
        if let Err(error) = conflicts {
            tracing::error!(%error, "the notes conflict consumer stopped");
        }
        if let Err(error) = sites {
            tracing::error!(%error, "the site event consumer stopped");
        }
    })
}

/// Apply provider-scoped archive progress reports to their operation projection.
fn spawn_archive_projections(
    pool: PgPool,
    publisher: NatsPublisher,
    health: Arc<RuntimeState>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tasks = tokio::task::JoinSet::new();
        for consumer in AI_ARCHIVE_REPORT_CONSUMERS {
            let pool = pool.clone();
            let publisher = publisher.clone();
            let health = Arc::clone(&health);
            tasks.spawn(async move {
                let provider = if consumer.filter_subject.contains(".chatgpt.") {
                    "chatgpt"
                } else {
                    "claude"
                };
                let outcome = platform_eventing::consumer::run(
                    publisher.context(),
                    &StreamSpec::event_stream(),
                    consumer.durable_name,
                    consumer.filter_subject,
                    &pool,
                    &ProgressProjection,
                    std::future::pending::<()>(),
                )
                .await;
                health.set_archive_report_ready(provider, false);
                outcome
            });
        }
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok(Ok(_)) => tracing::error!("an AI archive report consumer stopped"),
                Ok(Err(error)) => {
                    tracing::error!(%error, "an AI archive report consumer failed");
                }
                Err(error) => {
                    health.set_archive_report_ready("chatgpt", false);
                    health.set_archive_report_ready("claude", false);
                    tracing::error!(%error, "an AI archive report task failed");
                }
            }
        }
    })
}

/// Receive domain schedule registrations through Edge's sole bus connection.
fn spawn_schedule_registration(
    pool: PgPool,
    publisher: NatsPublisher,
    handler: RegistrationHandler,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let outcome = platform_eventing::consumer::run(
            publisher.context(),
            &StreamSpec::command_stream(),
            "platform_schedule_registration",
            "cmd.platform.schedule.registration_requested.v1",
            &pool,
            &handler,
            std::future::pending::<()>(),
        )
        .await;
        if let Err(error) = outcome {
            tracing::error!(%error, "the schedule-registration consumer stopped");
        }
    })
}

/// Erase single events-stream messages at the request of the AI archive importers (R5-12).
///
/// The durable is created by this consumer, like `platform_schedule_registration`, and the handler
/// uses Edge's own connection: Edge is the only identity allowed `STREAM.MSG.GET` and
/// `STREAM.MSG.DELETE`.
fn spawn_stream_erasure(pool: PgPool, publisher: NatsPublisher) -> tokio::task::JoinHandle<()> {
    let handler = StreamErasureHandler::new(publisher.context().clone());
    tokio::spawn(async move {
        let outcome = platform_eventing::consumer::run(
            publisher.context(),
            &StreamSpec::command_stream(),
            platform_eventing::stream_erasure::DURABLE,
            platform_eventing::stream_erasure::SUBJECT,
            &pool,
            &handler,
            std::future::pending::<()>(),
        )
        .await;
        if let Err(error) = outcome {
            tracing::error!(%error, "the stream-erasure consumer stopped");
        }
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("check-config") {
        return platform_http::check_config(ROLE);
    }
    platform_http::run(ROLE, EdgeRoutes).await
}
