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
use platform_eventing::BusConnection;
use platform_http::{RuntimeState, Serving};
use platform_persistence::Database;
use platform_public_api::archives;
use platform_scheduling::RegistrationHandler;
use sqlx::PgPool;

mod bus;
mod feeds;
mod library;

const ROLE: RuntimeRole = RuntimeRole::Edge;

/// The audience a session must carry to authenticate here.
///
/// Fixed by the binary, not read from configuration: an operator who could retarget the audience
/// could make a token minted for another surface valid at this one.
const AUDIENCE: &str = "edge";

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
/// A bound rather than a target — the same reason [`RETENTION_BATCH`] is one. An operation is terminated in one short transaction, so a hundred per minute drains any
/// backlog this deployment can produce without ever holding a lock set worth naming.
const RECONCILE_BATCH: i64 = 100;

/// How many rows one sweep removes from one table.
///
/// A bound rather than a target. An unbounded `delete` against a table nobody has pruned since the
/// deployment started takes a lock proportional to the neglect, on a database three services share.
/// A backlog therefore drains over successive hours; the sweep logs what it removed, so a count
/// pinned at this number is the signal that it is still draining.
const RETENTION_BATCH: i64 = 10_000;

/// Edge's contribution to its public listener.
struct EdgeRoutes;

impl platform_http::PublicRoutes for EdgeRoutes {
    /// Connect, apply the schema, build the routes, and start the background loops.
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
            Some(seed) => BusConnection::connect_with_nkey(bus.url.as_str(), seed).await,
            None => BusConnection::connect(bus.url.as_str()).await,
        }
        .map_err(|error| format!("the bus could not be reached: {error}"))?;
        bus::ensure_topology(&publisher).await?;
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
        let archive_enabled = archives::PROVIDERS
            .iter()
            .any(|provider| state.gateway.has_archive_receiver(provider));
        let staging = archives::staging::StagingSettings {
            root: config.archive_staging.root.clone(),
            interval: Duration::from_secs(config.archive_staging.sweep_interval_seconds),
            limits: archives::reaper::SweepLimits::default(),
            files: state.capture_files.clone(),
        };
        let uploads_enabled = archive_enabled || state.capture_files.is_some();
        if uploads_enabled {
            health.set_archive_staging_ready(
                archives::staging::staging_is_ready(
                    &staging.root,
                    &archives::staging::volume_free_bytes,
                )
                .await,
            );
        }
        for provider in archives::PROVIDERS {
            if state.gateway.has_archive_receiver(provider) {
                health.set_archive_receipt_ready(provider, false);
            }
        }

        // Shared with the observer rather than moved into the router, so the capability gauges are
        // computed from the SAME state the route reports (ADR-0008: one source for that fact, or
        // the two disagree and one of them is wrong).
        let state = Arc::new(state);
        let (watcher, finish) = bus::spawn(
            database.pool(),
            &publisher,
            &state,
            RegistrationHandler::new(config.scheduling.allowed_registrars.clone()),
            Duration::from_secs(config.retention.outbox_days.saturating_mul(24 * 60 * 60)),
        );
        let stale_after_seconds = config.operations.stale_after_seconds;
        let mut tasks = vec![
            watcher,
            spawn_observer(
                database.pool().clone(),
                publisher.clone(),
                Arc::clone(&state),
            ),
            spawn_retention(database.pool().clone(), config.retention.clone()),
            spawn_reconciler(database.pool().clone(), stale_after_seconds),
            library::spawn(&state),
        ];
        tasks.extend(feeds::spawn(
            database.pool(),
            &state,
            config.feeds.news_hour,
        ));
        // The reaper and the periodic staging readiness exist only where an archive or a file can arrive:
        // any other deployment never writes under the root, so there is nothing to reap.
        if uploads_enabled {
            tasks.push(tokio::spawn(archives::staging::run(
                database.pool().clone(),
                Arc::clone(health),
                staging,
                archives::staging::volume_free_bytes,
                Arc::clone(&state.archive_deliveries),
            )));
        }

        Ok(Serving {
            routes: platform_public_api::routes(state),
            database: Some(database),
            tasks,
            finish: Some(finish),
        })
    }
}

/// Copy the configuration into the API state: the assertion key, the web origin,
/// the per-actor allowance, the gateway, the staging root and ceiling, and the channel-digests client.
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
        state.feeds_daily_captures = config.feeds.daily_captures.into();
        state.sent_link_services = Arc::new(config.captures.sent_link_services.clone());
        state.archive_deliveries = Arc::new(archives::deliveries::Deliveries::new(
            archives::deliveries::request_wait(Duration::from_secs(public.request_timeout_seconds)),
        ));
    }
    state.gateway = platform_public_api::gateway::Gateway::from_config(&config.gateway);
    state.sites_gateway_peer = config.sites.gateway_peer;
    // ADR-0017: a site route without a class has no decided caller, so Edge does not start.
    platform_public_api::sites::check_routes(platform_public_api::sites::ROUTES)?;
    state.archive_staging_root = Arc::new(config.archive_staging.root.clone());
    state.capture_files = config.captures.file_root.clone().map(|root| {
        Arc::new(platform_public_api::capture_files::store::FileStore::new(
            root,
        ))
    });
    state.archive_max_bytes = config.archive_staging.max_archive_bytes;
    state.channel_digests = config.channel_digests.as_ref().map(|digests| {
        Arc::new(
            platform_public_api::channel_digests::ChannelDigestsClient::new(
                digests.listener,
                digests.service_secret.clone(),
            ),
        )
    });
    state.feed_reader = config.feeds.reader.as_ref().map(|reader| {
        Arc::new(platform_public_api::feed_reader::FeedReaderClient::new(
            state.gateway.clone(),
            reader.listener,
            reader.service_secret.clone(),
        ))
    });
    Ok(())
}

/// Sample the gauges that are properties of a set, forever.
///
/// Every failure here is logged and the tick continues. A sample that could not be taken is a gap
/// in a series; stopping the loop because one aggregate failed would turn that gap into a
/// permanent silence, which reads on a dashboard exactly like a healthy zero.
fn spawn_observer(
    pool: PgPool,
    bus: BusConnection,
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
            state.refresh_channel_digests().await;
            state.refresh_feed_reader().await;
            for provider in archives::PROVIDERS {
                if state.gateway.has_archive_receiver(provider) {
                    state.health.set_archive_receipt_ready(
                        provider,
                        state.gateway.archive_receiver_available(provider).await,
                    );
                }
            }
            if let Err(error) = platform_eventing::observe::sample(&pool).await {
                tracing::warn!(%error, "the outbox gauges could not be sampled");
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
/// SYSTEM wrote for its own correctness — a deduplication marker, a security decision, an
/// occurrence — and removing one changes nothing a person can see. Operation history
/// is the opposite: it is what a user reads at `GET /v1/operations/{id}`, so how long it is kept is
/// a product decision with somebody on the other end of it, and no milestone owns that decision.
/// `DEVELOPMENT.md` records it as open rather than leaving it to be discovered.
///
/// The relay and the consumers delete the old rows of the outbox and of the inbox themselves.
///
/// A failure in one table does not stop the others. They are independent windows over independent
/// tables, and a sweep that abandoned the rest because the audit table was locked would let three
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

    // This one needs no window at all: the table carries its own expiry, written by whoever created
    // the row, so "expired" is a fact rather than a policy.
    let idempotency = platform_idempotency::collect_expired(pool, now)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "the idempotency ledger could not be collected");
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

    let feeds = platform_feeds::sweep(pool, now)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "the feeds could not be swept");
            platform_feeds::Swept::default()
        });

    let removed = idempotency + audit + occurrences + feeds.removed + feeds.skipped;
    if removed > 0 {
        tracing::info!(
            idempotency,
            audit,
            occurrences,
            feeds = feeds.removed,
            skipped_entries = feeds.skipped,
            "retention sweep",
        );
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some("check-config") {
        return platform_http::check_config(ROLE);
    }
    platform_http::run(ROLE, EdgeRoutes).await
}
