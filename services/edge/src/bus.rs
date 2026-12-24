//! What Edge runs against the bus: the relay of the outbox and the seven consumers.
//!
//! `ratatoskr-service-runtime` supervises each of them on its own: one that stops is logged at once
//! with its error and starts again with a bounded backoff, and the others keep running. This module
//! starts them, tells `/health/ready` how they are, and creates a durable that is gone.

use std::sync::Arc;
use std::time::Duration;

use platform_eventing::stream_erasure::StreamErasureHandler;
use platform_eventing::{
    AI_ARCHIVE_REPORT_CONSUMERS, BusConnection, EDGE_INTERNAL_CONSUMERS, FixedConsumerSpec,
    Handler, StreamSpec, StreamState, ensure_fixed_topology,
};
use platform_http::{CheckName, Finish, RuntimeState};
use platform_operations::ProgressProjection;
use platform_public_api::ApiState;
use platform_public_api::site_events::{SiteEditConflicts, SiteEditReports, SiteEventProjection};
use platform_scheduling::RegistrationHandler;
use ratatoskr_service_runtime::{ComponentState, Readiness, Supervisor};
use sqlx::PgPool;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// How often the state of the tasks and of the connection is copied into readiness.
///
/// One second. The read is free, so the interval only bounds how stale `/health/ready` can be.
const WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// How long the tasks may take to finish what they started when the process stops.
///
/// The unit allows 130 seconds and rule V6 gives up to 120 of them to the listeners. Work that is cut
/// off is not lost: the bus delivers a message again, and a claimed row returns after its lease.
const FINISH_LIMIT: Duration = Duration::from_secs(8);

/// Declare the two streams, every durable and the KV bucket, each only where it is missing.
pub(crate) async fn ensure_topology(bus: &BusConnection) -> Result<(), String> {
    // The names and limits are stated once in `platform_eventing::stream`, so this process, the
    // NATS permission file, and the operator commands cannot disagree about them.
    for spec in [StreamSpec::command_stream(), StreamSpec::event_stream()] {
        let state = bus
            .ensure_stream(&spec)
            .await
            .map_err(|error| format!("the stream {} could not be declared: {error}", spec.name))?;
        // Existing streams are deliberately reported, not reconciled: changing or deleting one is an
        // operator action because it can discard work or change retention.
        if let StreamState::Existing { mismatches } = state
            && !mismatches.is_empty()
        {
            tracing::warn!(
                stream = %spec.name,
                mismatches = ?mismatches,
                "the stream on the broker was created with different limits and was NOT reconciled; \
                 update or delete it on the broker"
            );
        }
    }
    // Both streams exist, so every durable and the browser-worker completion bucket can be created
    // in one place. A service verifies its durable at startup and never creates it (CONTRACTS.md
    // S02 rule 6), so a durable missing here is a service that never becomes ready, and a durable
    // that differs from its spec stops this process at startup rather than being modified.
    ensure_fixed_topology(bus.context()).await.map_err(|error| {
        format!("the fixed consumers and KV bucket could not be declared: {error}")
    })
}

/// Start the relay and the consumers. Returns the loop that watches them, and what ends them and the
/// archive deliveries.
pub(crate) fn spawn(
    pool: &PgPool,
    bus: &BusConnection,
    state: &ApiState,
    registration: RegistrationHandler,
    keep_published: Duration,
) -> (JoinHandle<()>, Finish) {
    let readiness = Readiness::new();
    let mut tasks = Supervisor::new(readiness.clone(), CancellationToken::new());
    platform_eventing::spawn_relay(&mut tasks, pool.clone(), bus, keep_published);

    let mut read = Consumers {
        tasks: &mut tasks,
        pool,
        bus,
    };
    // The two projections of operations also send the edit events of a site (SITE-027).
    let hub = &state.site_events;
    let [reports, schedules, erasures, conflicts, sites] = &EDGE_INTERNAL_CONSUMERS;
    let own = [
        (reports, CheckName::ConsumerOperationReports),
        (schedules, CheckName::ConsumerScheduleRegistrations),
        (erasures, CheckName::ConsumerStreamErasures),
        (conflicts, CheckName::ConsumerNoteConflicts),
        (sites, CheckName::ConsumerSiteEvents),
    ];
    read.with(
        reports,
        SiteEditReports {
            hub: Arc::clone(hub),
        },
    );
    read.with(schedules, registration);
    read.with(erasures, StreamErasureHandler::new(bus.context().clone()));
    read.with(
        conflicts,
        SiteEditConflicts {
            hub: Arc::clone(hub),
        },
    );
    read.with(
        sites,
        SiteEventProjection {
            hub: Arc::clone(hub),
        },
    );
    for spec in &AI_ARCHIVE_REPORT_CONSUMERS {
        read.with(spec, ProgressProjection);
    }

    let watched = Watched {
        readiness,
        bus: bus.clone(),
        health: Arc::clone(&state.health),
        own: own.map(|(spec, check)| (spec.durable_name, check)),
        archives: ["chatgpt", "claude"]
            .into_iter()
            .filter(|provider| state.gateway.has_archive_receiver(provider))
            .collect(),
    };
    // Before the listeners open, so a process that never read its durables was never ready.
    watched.report();
    let deliveries = Arc::clone(&state.archive_deliveries);
    let finish = Finish::new(async move {
        let ((), drained) = tokio::join!(deliveries.stop(), tasks.drain(FINISH_LIMIT));
        if let Err(error) = drained {
            tracing::warn!(%error, "bus tasks were cut off; their messages are delivered again");
        }
    });
    (tokio::spawn(watched.run()), finish)
}

struct Consumers<'a> {
    tasks: &'a mut Supervisor,
    pool: &'a PgPool,
    bus: &'a BusConnection,
}

impl Consumers<'_> {
    fn with(&mut self, spec: &FixedConsumerSpec, handler: impl Handler) {
        platform_eventing::spawn_consumer(self.tasks, self.pool.clone(), self.bus, spec, handler);
    }
}

struct Watched {
    readiness: Readiness,
    bus: BusConnection,
    health: Arc<RuntimeState>,
    /// The durables of Edge and their checks.
    own: [(&'static str, CheckName); EDGE_INTERNAL_CONSUMERS.len()],
    /// The archive providers that this deployment has a receiver for.
    archives: Vec<&'static str>,
}

impl Watched {
    /// Copy the state of each task into `/health/ready`, and answer whether Edge reads all of its
    /// own durables.
    fn report(&self) -> bool {
        self.health.set_bus_reachable(self.bus.is_connected());
        let mut all_run = true;
        for (name, state) in self.readiness.components() {
            let ready = state == ComponentState::Ready;
            if name == "outbox" {
                self.health.set_outbox_publishing(ready);
            } else if let Some(provider) = self
                .archives
                .iter()
                .find(|provider| name.contains(**provider))
            {
                self.health.set_archive_report_ready(provider, ready);
            } else if let Some((_, check)) = self.own.iter().find(|(durable, _)| *durable == name) {
                self.health.set_consumer_running(*check, ready);
                all_run &= ready;
            }
        }
        all_run
    }

    /// Report forever, and declare the topology again while a consumer of Edge is down.
    ///
    /// A consumer compares its durable and never creates one. If an operator deletes a durable, or
    /// the broker loses its store, only this process can bring it back, for itself and for the other
    /// services.
    async fn run(self) {
        let mut ticker = tokio::time::interval(WATCH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut down = 0_u32;
        loop {
            ticker.tick().await;
            if self.report() {
                down = 0;
                continue;
            }
            down = down.saturating_add(1);
            // Not while the connection is gone: each request would only wait for its timeout.
            if down.is_multiple_of(REPAIR_TICKS)
                && self.bus.is_connected()
                && let Err(error) = ensure_topology(&self.bus).await
            {
                tracing::error!(%error, "the bus topology could not be repaired");
            }
        }
    }
}

/// A consumer of Edge is down for this many ticks in a row before the topology is declared again, and
/// between two attempts.
const REPAIR_TICKS: u32 = 5;
