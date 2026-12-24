//! A stopped consumer is visible by name and comes back (`docs/specs/bus-topology.md`).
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

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::Instant;

use async_nats::jetstream;
use platform_eventing::{BusConnection, COMMAND_STREAM, EVENT_STREAM, StreamSpec};
use platform_persistence::test_support::TestDatabase;
use tokio::net::TcpListener;
use tokio::sync::watch;

mod boot_support;

use boot_support::{
    BOOT_CREDENTIAL, POLL_INTERVAL, READY_TIMEOUT, built_binary, bus_url, drain, probe_ready,
    public_get, seed_browser_session, strip_ansi, terminate, wait_until_ready,
};

const ADMIN_PORT: u16 = 9478;

/// Serializes the tests, because both use the ports and the durables of Edge.
static EDGE_LOCK: Mutex<()> = Mutex::new(());

/// A durable that Edge reads: its stream, its name, one subject of its filter and its check.
type Consumer = (&'static str, &'static str, &'static str, &'static str);

const SITES: Consumer = (
    EVENT_STREAM,
    "platform_site_events",
    "evt.sites.draft.changed.v1",
    "consumer_site_events",
);

const OTHERS: [Consumer; 6] = [
    (
        EVENT_STREAM,
        platform_eventing::EDGE_PROJECTION_CONSUMER,
        "evt.platform.operation.reported.v1",
        "consumer_operation_reports",
    ),
    (
        EVENT_STREAM,
        platform_eventing::NOTES_CONFLICT_CONSUMER,
        "evt.notes.conflict.raised.v1",
        "consumer_note_conflicts",
    ),
    (
        COMMAND_STREAM,
        "platform_schedule_registration",
        "cmd.platform.schedule.registration_requested.v1",
        "consumer_schedule_registrations",
    ),
    (
        COMMAND_STREAM,
        platform_eventing::stream_erasure::DURABLE,
        platform_eventing::stream_erasure::SUBJECT,
        "consumer_stream_erasures",
    ),
    (
        EVENT_STREAM,
        "platform_ai_archive_chatgpt_projection",
        "evt.ai-archive.chatgpt.operation.reported.v1",
        "archive_chatgpt_report",
    ),
    (
        EVENT_STREAM,
        "platform_ai_archive_claude_projection",
        "evt.ai-archive.claude.operation.reported.v1",
        "archive_claude_report",
    ),
];

/// Whether `/health/ready` shows each check in `state` before the timeout.
fn wait_until(consumers: &[Consumer], state: &str) -> bool {
    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(response) = probe_ready(ADMIN_PORT)
            && consumers.iter().all(|(_, _, _, check)| {
                response.contains(&format!(r#"{{"name":"{check}","state":"{state}""#))
            })
        {
            return true;
        }
        sleep(POLL_INTERVAL);
    }
    false
}

/// Delete each durable while Edge reads it, and keep it away.
///
/// A push consumer of the same name makes each restart fail, so the outage lasts until the test ends it
/// and the assertion does not race the first restart.
async fn stop(bus: &BusConnection, consumers: &[Consumer]) {
    for (stream, durable, subject, _) in consumers {
        let stream = bus.context().get_stream(*stream).await.expect("the stream");
        stream
            .delete_consumer(durable)
            .await
            .expect("the durable of the running consumer is deleted");
        stream
            .create_consumer(jetstream::consumer::push::Config {
                durable_name: Some((*durable).to_owned()),
                deliver_subject: format!("test.consumer_supervision.{durable}"),
                filter_subject: (*subject).to_owned(),
                ..jetstream::consumer::push::Config::default()
            })
            .await
            .expect("the blocking push consumer");
    }
}

async fn allow(bus: &BusConnection, consumers: &[Consumer]) {
    for (stream, durable, _, _) in consumers {
        bus.context()
            .get_stream(*stream)
            .await
            .expect("the stream")
            .delete_consumer(durable)
            .await
            .expect("the blocking consumer is deleted");
    }
}

/// B-11. One consumer stops while the others run, and then all the others stop. Edge logs each with its
/// error, shows it by name while it is down, and reads it again without a restart of the process.
#[test]
fn a_stopped_consumer_is_logged_shown_by_name_and_restarted() {
    let _edge = EDGE_LOCK.lock().expect("the lock of the edge process");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a fixture runtime");
    let database = runtime
        .block_on(TestDatabase::create())
        .expect("a prepared database");
    let bus = runtime.block_on(async {
        let bus = BusConnection::connect(&bus_url())
            .await
            .expect("a test JetStream server");
        for spec in [StreamSpec::command_stream(), StreamSpec::event_stream()] {
            bus.ensure_stream(&spec).await.expect("the stream");
        }
        for (stream, durable, _, _) in OTHERS.iter().chain([&SITES]) {
            let stream = bus.context().get_stream(*stream).await.expect("the stream");
            let _ = stream.delete_consumer(durable).await;
        }
        bus
    });
    let staging = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/archive-staging-boot")
        .join(uuid::Uuid::now_v7().simple().to_string());
    std::fs::create_dir_all(&staging).expect("a staging root");

    // The two archive checks exist only when Edge has a receiver for the provider.
    let mut child = Command::new(built_binary("ratatoskr-edge"))
        .envs([
            ("RATATOSKR__PUBLIC__BIND", "127.0.0.1:8108"),
            ("RATATOSKR__ADMIN__BIND", "127.0.0.1:9478"),
            ("RATATOSKR__DATABASE__URL", database.url().as_str()),
            ("RATATOSKR__BUS__URL", bus_url().as_str()),
        ])
        .envs(archive_routes())
        .env("RATATOSKR__ARCHIVE_STAGING__ROOT", &staging)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("edge starts");
    let ready = wait_until_ready(ADMIN_PORT);

    runtime.block_on(stop(&bus, &[SITES]));
    let unready = wait_until(&[SITES], "fail");
    let others_run = wait_until(&OTHERS, "pass");
    runtime.block_on(allow(&bus, &[SITES]));
    let recovered = wait_until(&[SITES], "pass");

    runtime.block_on(stop(&bus, &OTHERS));
    let all_unready = wait_until(&OTHERS, "fail");
    runtime.block_on(allow(&bus, &OTHERS));
    let all_recovered = wait_until(&OTHERS, "pass") && wait_until_ready(ADMIN_PORT);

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
    std::fs::remove_dir_all(&staging).expect("the staging root is removed");

    assert!(ready, "edge was never ready\n{log}");
    assert!(unready, "the stopped consumer is not shown\n{log}");
    assert!(others_run, "the other consumers stopped too\n{log}");
    assert!(recovered, "the consumer did not come back\n{log}");
    assert!(all_unready, "a stopped consumer is not shown\n{log}");
    assert!(all_recovered, "a consumer did not come back\n{log}");
    assert_eq!(status.code(), Some(0), "edge did not drain\n{log}");
    for (_, durable, _, _) in OTHERS.iter().chain([&SITES]) {
        assert!(
            log.lines().any(|line| {
                line.contains("a supervised task stopped")
                    && line.contains(durable)
                    && line.contains("the bus stopped the delivery")
            }),
            "the log does not name {durable} and its error\n{log}"
        );
    }
}

/// The routes of the two archive receivers from the shipped example. Nothing listens there.
fn archive_routes() -> Vec<(String, String)> {
    let example = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/systemd/edge.conf.example"),
    )
    .expect("the Edge example");
    example
        .lines()
        .map(str::trim)
        .filter(|line| {
            line.starts_with("RATATOSKR__GATEWAY__ROUTES__")
                || line.starts_with("RATATOSKR__PUBLIC__REQUEST_TIMEOUT_SECONDS=")
                || line.starts_with("RATATOSKR__PUBLIC__MAX_BODY_BYTES=")
        })
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// A bus that can go away: a proxy in front of the test server, which cuts its connections and refuses
/// new ones while `up` is false.
async fn proxy(up: watch::Receiver<bool>) -> SocketAddr {
    let server = bus_url().trim_start_matches("nats://").to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = listener.local_addr().expect("its address");
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let mut up = up.clone();
            let server = server.clone();
            tokio::spawn(async move {
                if !*up.borrow_and_update() {
                    return;
                }
                let mut server = tokio::net::TcpStream::connect(server)
                    .await
                    .expect("the test JetStream server");
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}
                    _ = up.changed() => {}
                }
            });
        }
    });
    address
}

/// The status line of `GET /health/live`.
fn liveness() -> String {
    let mut socket = TcpStream::connect(("127.0.0.1", ADMIN_PORT)).expect("the admin listener");
    socket
        .write_all(b"GET /health/live HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .expect("a request");
    let mut response = String::new();
    socket.read_to_string(&mut response).expect("an answer");
    response.lines().next().unwrap_or_default().to_owned()
}

/// B-12. The bus goes away. Edge says so in its readiness, stays alive, still answers what needs only
/// the database, and connects again by itself.
#[test]
fn edge_without_its_bus_stays_alive_and_answers_from_the_database() {
    let _edge = EDGE_LOCK.lock().expect("the lock of the edge process");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a fixture runtime");
    let database = runtime
        .block_on(TestDatabase::create())
        .expect("a prepared database");
    seed_browser_session(&runtime, &database);
    let (switch, up) = watch::channel(true);
    let address = runtime.block_on(proxy(up));

    let mut child = Command::new(built_binary("ratatoskr-edge"))
        .env("RATATOSKR__PUBLIC__BIND", "127.0.0.1:8108")
        .env("RATATOSKR__ADMIN__BIND", "127.0.0.1:9478")
        .env("RATATOSKR__DATABASE__URL", database.url())
        .env("RATATOSKR__BUS__URL", format!("nats://{address}"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("edge starts");
    let ready = wait_until_ready(ADMIN_PORT);

    switch.send(false).expect("the proxy runs");
    let own: Vec<Consumer> = OTHERS
        .iter()
        .chain([&SITES])
        .filter(|(_, _, _, check)| check.starts_with("consumer_"))
        .copied()
        .collect();
    let unready = wait_until(&own, "fail");
    let probe = probe_ready(ADMIN_PORT);
    let live = liveness();
    let read = public_get(8108, "/v1/operations", BOOT_CREDENTIAL);

    switch.send(true).expect("the proxy runs");
    let recovered = wait_until_ready(ADMIN_PORT);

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
    assert!(unready, "the consumers are not shown as stopped\n{log}");
    let probe = probe.expect("a readiness answer");
    assert!(probe.starts_with("HTTP/1.1 503"), "{probe}");
    assert!(probe.contains(r#"{"name":"bus","state":"fail""#), "{probe}");
    assert_eq!(live, "HTTP/1.1 200 OK");
    let (status_line, _) = read.expect("an answer of the public listener");
    assert_eq!(status_line, "HTTP/1.1 200 OK");
    assert!(recovered, "edge did not connect again\n{log}");
    assert_eq!(status.code(), Some(0), "edge did not drain\n{log}");
}
