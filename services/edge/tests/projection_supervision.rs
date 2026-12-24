//! A stopped projection consumer is visible and comes back (`docs/specs/bus-topology.md`).
//!
//! It runs the shipped binary against a real `JetStream` server, because the readiness of the process
//! and the line in its log are what an operator sees.

#![cfg(unix)]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]
#![allow(
    dead_code,
    reason = "this binary uses a part of the shared boot helpers"
)]

use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::Instant;

use async_nats::jetstream;
use platform_eventing::{EVENT_STREAM, NatsPublisher, StreamSpec};
use platform_persistence::test_support::TestDatabase;

mod boot_support;

use boot_support::{
    POLL_INTERVAL, READY_TIMEOUT, built_binary, bus_url, drain, probe_ready, strip_ansi, terminate,
    wait_until_ready,
};

const ADMIN_PORT: u16 = 9478;

/// One of the three durables that Edge's projections read.
const DURABLE: &str = "platform_site_events";

/// Whether `/health/ready` answers `503` with a failing `projections` check before the timeout.
fn wait_until_projections_fail() -> bool {
    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(response) = probe_ready(ADMIN_PORT)
            && response.starts_with("HTTP/1.1 503")
            && response.contains(r#"{"name":"projections","state":"fail""#)
        {
            return true;
        }
        sleep(POLL_INTERVAL);
    }
    false
}

/// B-11. One projection consumer stops while the other two run. Edge logs it with its error, is
/// unready while it is down, and is ready again after the consumer came back by itself.
#[test]
fn a_stopped_projection_consumer_is_logged_makes_edge_unready_and_restarts() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a fixture runtime");
    let database = runtime
        .block_on(TestDatabase::create())
        .expect("a prepared database");
    let stream = runtime.block_on(async {
        let publisher = NatsPublisher::connect(&bus_url())
            .await
            .expect("a test JetStream server");
        publisher
            .ensure_stream(&StreamSpec::event_stream())
            .await
            .expect("the event stream");
        let stream = publisher
            .context()
            .get_stream(EVENT_STREAM)
            .await
            .expect("the event stream exists");
        let _ = stream.delete_consumer(DURABLE).await;
        stream
    });

    let mut child = Command::new(built_binary("ratatoskr-edge"))
        .envs([
            ("RATATOSKR__PUBLIC__BIND", "127.0.0.1:8108"),
            ("RATATOSKR__ADMIN__BIND", "127.0.0.1:9478"),
            ("RATATOSKR__DATABASE__URL", database.url().as_str()),
            ("RATATOSKR__BUS__URL", bus_url().as_str()),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("edge starts");
    let ready = wait_until_ready(ADMIN_PORT);

    // A push consumer of the same name keeps the restart failing, so the outage lasts until the
    // test ends it and the assertion does not race the first restart.
    runtime.block_on(async {
        stream
            .delete_consumer(DURABLE)
            .await
            .expect("the durable of the running projection is deleted");
        stream
            .create_consumer(jetstream::consumer::push::Config {
                durable_name: Some(DURABLE.to_owned()),
                deliver_subject: "test.projection_supervision".to_owned(),
                filter_subject: "evt.site.>".to_owned(),
                ..jetstream::consumer::push::Config::default()
            })
            .await
            .expect("the blocking push consumer");
    });
    let unready = wait_until_projections_fail();

    runtime.block_on(async {
        stream
            .delete_consumer(DURABLE)
            .await
            .expect("the blocking consumer is deleted");
    });
    let recovered = wait_until_ready(ADMIN_PORT);
    let pulled = runtime.block_on(async {
        stream
            .get_consumer::<jetstream::consumer::pull::Config>(DURABLE)
            .await
            .is_ok()
    });

    terminate(&child);
    let status = child.wait().expect("edge exits");
    let log = format!(
        "{}{}",
        strip_ansi(&drain(child.stdout.take())),
        drain(child.stderr.take())
    );
    runtime
        .block_on(database.cleanup())
        .expect("the fixture database must drop");

    assert!(ready, "edge was never ready\n{log}");
    assert!(unready, "edge stayed ready without a projection\n{log}");
    assert!(recovered, "edge did not recover\n{log}");
    assert!(pulled, "the projection did not recreate its durable\n{log}");
    assert_eq!(status.code(), Some(0), "edge did not drain\n{log}");
    let stopped: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("a projection consumer stopped"))
        .collect();
    assert!(
        stopped
            .first()
            .is_some_and(|line| line.contains("consumer deleted")),
        "the first line names the error\n{log}"
    );
    assert!(
        stopped.iter().all(|line| line.contains("site_events")),
        "only the stopped projection is reported\n{log}"
    );
}
