//! The delivery of a finalized archive outlives the request that started it.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::response::IntoResponse as _;
use axum::routing::post;
use futures_util::StreamExt as _;
use http::StatusCode;
use platform_persistence::test_support::TestDatabase;
use platform_public_api::archives::deliveries::{Deliveries, MAX_RUNNING};
use platform_public_api::archives::reaper::{SweepLimits, SweepReport, sweep_once};
use sqlx::Connection as _;
use tokio::sync::{Semaphore, mpsc};

mod support;

use support::{
    device_credential, finalize_request, prepare_and_open, put_chunk, seed_device, send,
    sha256_hex, state,
};

const CHUNK: usize = 65_536;
/// Long enough for every step that a test expects to end by itself.
const LIMIT: Duration = Duration::from_secs(20);

/// What the importer saw of one delivery: the bytes, and whether the body ended as complete.
type Seen = (usize, bool);

async fn read(body: Body) -> Seen {
    body.into_data_stream()
        .fold((0, true), |(size, complete), frame| async move {
            frame.map_or((size, false), |frame| (size + frame.len(), complete))
        })
        .await
}

/// An importer that reads no byte of a delivery before the test lets it.
struct Importer {
    address: std::net::SocketAddr,
    /// One message for each delivery that began.
    began: mpsc::Receiver<()>,
    /// One message for each delivery that ended.
    ended: mpsc::Receiver<Seen>,
    /// One permit lets one delivery go on.
    go: Arc<Semaphore>,
    answer: Arc<AtomicU16>,
}

impl Importer {
    async fn start() -> Self {
        let (began, began_receiver) = mpsc::channel(16);
        let (ended, ended_receiver) = mpsc::channel(16);
        let go = Arc::new(Semaphore::new(0));
        let answer = Arc::new(AtomicU16::new(202));
        let handler = {
            let (go, answer) = (Arc::clone(&go), Arc::clone(&answer));
            move |body: Body| {
                let (began, ended) = (began.clone(), ended.clone());
                let (go, answer) = (Arc::clone(&go), Arc::clone(&answer));
                async move {
                    began.send(()).await.expect("the test listens");
                    go.acquire().await.expect("a permit").forget();
                    let _ = ended.send(read(body).await).await;
                    let status = StatusCode::from_u16(answer.load(Ordering::SeqCst))
                        .expect("a scripted status");
                    let body = serde_json::json!({
                        "code": "chatgpt.account.unmapped",
                        "message": "This user is not set up for archive import.",
                        "retryable": false,
                    });
                    (status, axum::Json(body)).into_response()
                }
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback listener");
        let address = listener.local_addr().expect("an address");
        let router = Router::new().route("/v1/ai-archives/receipt", post(handler));
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self {
            address,
            began: began_receiver,
            ended: ended_receiver,
            go,
            answer,
        }
    }

    async fn wait_until_it_began(&mut self) {
        tokio::time::timeout(LIMIT, self.began.recv())
            .await
            .expect("a delivery begins")
            .expect("the importer runs");
    }

    async fn wait_until_it_ended(&mut self) -> Seen {
        tokio::time::timeout(LIMIT, self.ended.recv())
            .await
            .expect("a delivery ends")
            .expect("the importer runs")
    }
}

/// One uploaded archive that waits for its finalize.
struct Upload {
    path: String,
    token: String,
}

struct Edge {
    harness: TestDatabase,
    api: Router,
    deliveries: Arc<Deliveries>,
    credential: String,
    staging: tempfile::TempDir,
}

impl Edge {
    async fn start(importer: &Importer, wait: Duration) -> Self {
        let harness = TestDatabase::create().await.expect("a test database");
        let device = seed_device(harness.pool()).await;
        let staging = tempfile::tempdir().expect("a staging root");
        let (api, deliveries) = process(&harness, importer, &staging, wait);
        let credential = device_credential(&api, device).await;
        Self {
            harness,
            api,
            deliveries,
            credential,
            staging,
        }
    }

    async fn upload(&self, key: &str, archive: &[u8], chunk: usize) -> Upload {
        let (_, path, token) = prepare_and_open(
            &self.api,
            &self.credential,
            key,
            &sha256_hex(archive),
            archive.len(),
            u32::try_from(chunk).expect("a chunk size"),
        )
        .await;
        for (index, bytes) in archive.chunks(chunk).enumerate() {
            let index = u32::try_from(index).expect("an index");
            let status = put_chunk(
                &self.api,
                &self.credential,
                &path,
                &token,
                index,
                bytes.to_vec(),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        Upload { path, token }
    }

    async fn finalize(&self, upload: &Upload) -> (StatusCode, serde_json::Value) {
        self.finalize_as(upload, &self.credential).await
    }

    /// The answer after the importer has ended. Edge still reads the answer of the importer and
    /// records it, so for a moment it truthfully says that the delivery runs.
    async fn finalize_after_the_end(&self, upload: &Upload) -> (StatusCode, serde_json::Value) {
        tokio::time::timeout(LIMIT, async {
            loop {
                let answer = self.finalize(upload).await;
                if answer.1["code"] != "platform.ai_archive.finalize_running" {
                    return answer;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the end of the delivery is recorded")
    }

    async fn finalize_as(
        &self,
        upload: &Upload,
        credential: &str,
    ) -> (StatusCode, serde_json::Value) {
        let request = finalize_request(&upload.path, &upload.token, credential);
        tokio::time::timeout(LIMIT, send(&self.api, request))
            .await
            .expect("finalize answers in time")
    }

    fn directory(&self, upload: &Upload) -> PathBuf {
        self.staging.path().join(&upload.token)
    }

    async fn session_state(&self, upload: &Upload) -> String {
        sqlx::query_scalar(
            "select session_state from operations.upload_transfers where resumption_token = $1",
        )
        .bind(&upload.token)
        .fetch_one(self.harness.pool())
        .await
        .expect("the session")
    }

    async fn sweep(&self) -> SweepReport {
        sweep_once(
            self.harness.pool(),
            self.staging.path(),
            jiff::Timestamp::now(), // wall-clock: the sessions of this file open at the real time
            &SweepLimits::default(),
            &self.deliveries,
        )
        .await
        .expect("a sweep")
    }
}

/// One Edge process: its routes and its running deliveries.
fn process(
    harness: &TestDatabase,
    importer: &Importer,
    staging: &tempfile::TempDir,
    wait: Duration,
) -> (Router, Arc<Deliveries>) {
    let deliveries = Arc::new(Deliveries::new(wait));
    let mut api = state(harness, importer.address);
    api.archive_staging_root = Arc::new(staging.path().to_owned());
    api.archive_deliveries = Arc::clone(&deliveries);
    (support::app_with_limit(api, 16 * 1024 * 1024), deliveries)
}

fn archive(size: usize) -> Vec<u8> {
    (0..size)
        .map(|index| u8::try_from(index % 251).expect("a byte"))
        .collect()
}

fn assert_running(answer: &(StatusCode, serde_json::Value)) {
    assert_eq!(answer.0, StatusCode::SERVICE_UNAVAILABLE, "{}", answer.1);
    assert_eq!(answer.1["code"], "platform.ai_archive.finalize_running");
    assert_eq!(answer.1["retryable"], true);
}

fn bytes_in(directory: &std::path::Path) -> u64 {
    std::fs::read_dir(directory)
        .expect("the staging directory")
        .map(|entry| entry.expect("an entry").metadata().expect("a file").len())
        .sum()
}

/// The device goes away and comes back. It joins the delivery that runs, and the importer gets the
/// archive once.
#[tokio::test]
async fn a_delivery_goes_on_without_its_client() {
    let mut importer = Importer::start().await;
    let edge = Edge::start(&importer, LIMIT).await;
    let bytes = archive(3 * CHUNK + 5);
    let upload = edge.upload("gone", &bytes, CHUNK).await;

    {
        let first = edge.finalize(&upload);
        tokio::pin!(first);
        tokio::select! {
            answer = &mut first => panic!("the importer has not answered: {answer:?}"),
            () = importer.wait_until_it_began() => {}
        }
    }
    assert_eq!(
        bytes_in(&edge.directory(&upload)),
        bytes.len() as u64,
        "Edge keeps no second copy of the archive"
    );

    importer.go.add_permits(1);
    let (status, body) = edge.finalize(&upload).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"], "stored");
    assert_eq!(importer.wait_until_it_ended().await, (bytes.len(), true));
    assert!(importer.began.try_recv().is_err(), "one delivery");
    assert!(!edge.directory(&upload).exists());

    edge.harness.cleanup().await.expect("cleanup");
}

/// A delivery that takes longer than one request answers that it runs. The result waits for the
/// device, also after the import has ended and the reaper has passed.
#[tokio::test]
async fn a_long_delivery_answers_that_it_runs_and_keeps_its_result() {
    let mut importer = Importer::start().await;
    let edge = Edge::start(&importer, Duration::from_millis(50)).await;
    let bytes = archive(CHUNK + 5);
    let upload = edge.upload("long", &bytes, CHUNK).await;

    assert_running(&edge.finalize(&upload).await);
    assert_running(&edge.finalize(&upload).await);
    importer.wait_until_it_began().await;
    importer.go.add_permits(1);
    assert_eq!(importer.wait_until_it_ended().await, (bytes.len(), true));
    tokio::time::timeout(LIMIT, async {
        while edge.session_state(&upload).await != "finalized" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the delivery is recorded");

    sqlx::query(
        "update operations.operations
            set status = 'succeeded', accepted_at = now() - interval '2 hours',
                terminated_at = now() - interval '1 hour'",
    )
    .execute(edge.harness.pool())
    .await
    .expect("the import ended");
    assert_eq!(edge.sweep().await.finalized, 0);

    let (status, body) = edge.finalize_after_the_end(&upload).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"], "stored");
    assert!(importer.began.try_recv().is_err(), "one delivery");

    edge.harness.cleanup().await.expect("cleanup");
}

/// A refusal that arrives while nobody waits is not lost, and only its own device can read it.
#[tokio::test]
async fn a_refusal_waits_for_its_device() {
    let mut importer = Importer::start().await;
    importer.answer.store(403, Ordering::SeqCst);
    let edge = Edge::start(&importer, Duration::from_millis(50)).await;
    let upload = edge.upload("refused", &archive(CHUNK + 5), CHUNK).await;
    let other = seed_device(edge.harness.pool()).await;
    let other = device_credential(&edge.api, other).await;

    assert_running(&edge.finalize(&upload).await);
    let (status, _) = edge.finalize_as(&upload, &other).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a running delivery");
    importer.wait_until_it_began().await;
    importer.go.add_permits(1);
    importer.wait_until_it_ended().await;
    tokio::time::timeout(LIMIT, async {
        while edge.directory(&upload).exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the refusal ends the session");
    edge.sweep().await;

    let (status, _) = edge.finalize_as(&upload, &other).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a finished delivery");
    for _ in 0..2 {
        let (status, body) = edge.finalize_after_the_end(&upload).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "chatgpt.account.unmapped");
    }
    assert!(importer.began.try_recv().is_err(), "one delivery");

    edge.harness.cleanup().await.expect("cleanup");
}

/// A stored chunk that changes after the check stops the request. The importer sees a body that
/// broke off, never one that reads as complete.
#[tokio::test]
async fn a_chunk_that_changes_during_the_delivery_breaks_the_body_off() {
    // More than the buffers of a loopback connection hold, so Edge has not read the last chunk when
    // the importer begins.
    const LARGE: usize = 8 * 1024 * 1024;
    let mut importer = Importer::start().await;
    let edge = Edge::start(&importer, LIMIT).await;
    let bytes = archive(4 * LARGE);

    for (key, new_size) in [("shorter", LARGE - 1), ("longer", LARGE + 1), ("gone", 0)] {
        let upload = edge.upload(key, &bytes, LARGE).await;
        let last = edge.directory(&upload).join("3.chunk");
        let change = async {
            importer.wait_until_it_began().await;
            if new_size == 0 {
                std::fs::remove_file(&last).expect("the last chunk goes");
            } else {
                std::fs::write(&last, vec![b'x'; new_size]).expect("the last chunk changes");
            }
            importer.go.add_permits(1);
        };
        let (answer, ()) = tokio::join!(edge.finalize(&upload), change);

        assert_eq!(
            answer.1["code"], "edge.upstream_unavailable",
            "{key}: {}",
            answer.1
        );
        assert_eq!(answer.1["retryable"], true, "{key}");
        let (size, complete) = importer.wait_until_it_ended().await;
        assert!(!complete, "{key}: {size} bytes read as a complete body");
        assert_eq!(edge.session_state(&upload).await, "open", "{key}");
    }

    edge.harness.cleanup().await.expect("cleanup");
}

/// The session ends while its archive is on the way. The reaper leaves the chunks to the delivery.
#[tokio::test]
async fn the_reaper_leaves_a_running_delivery_alone() {
    let mut importer = Importer::start().await;
    let edge = Edge::start(&importer, Duration::from_millis(50)).await;
    let bytes = archive(CHUNK + 5);
    let upload = edge.upload("expired", &bytes, CHUNK).await;
    sqlx::query("update operations.upload_transfers set expires_at = now() + interval '1 minute'")
        .execute(edge.harness.pool())
        .await
        .expect("a session at its end");

    assert_running(&edge.finalize(&upload).await);
    importer.wait_until_it_began().await;
    let left: f64 = sqlx::query_scalar(
        "select extract(epoch from expires_at - now())::float8 from operations.upload_transfers",
    )
    .fetch_one(edge.harness.pool())
    .await
    .expect("the expiry");
    assert!(left > 3600.0, "a delivery gives its session time: {left} s");

    sqlx::query(
        "update operations.upload_transfers
            set opened_at = now() - interval '2 days', expires_at = now() - interval '1 day'",
    )
    .execute(edge.harness.pool())
    .await
    .expect("an expired session");
    assert_eq!(edge.sweep().await.expired, 0);
    assert!(edge.directory(&upload).is_dir());

    importer.go.add_permits(1);
    assert_eq!(importer.wait_until_it_ended().await, (bytes.len(), true));
    let (status, body) = edge.finalize_after_the_end(&upload).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    edge.harness.cleanup().await.expect("cleanup");
}

/// A stop of Edge breaks the delivery off, and the next process starts it again from the chunks.
#[tokio::test]
async fn a_stop_ends_the_delivery_and_the_next_process_repeats_it() {
    let mut importer = Importer::start().await;
    let edge = Edge::start(&importer, Duration::from_millis(50)).await;
    let bytes = archive(CHUNK + 5);
    let upload = edge.upload("stop", &bytes, CHUNK).await;
    assert_running(&edge.finalize(&upload).await);
    importer.wait_until_it_began().await;

    tokio::time::timeout(Duration::from_secs(5), edge.deliveries.stop())
        .await
        .expect("a stop is bounded");
    assert_running(&edge.finalize(&upload).await);
    assert!(
        importer.began.try_recv().is_err(),
        "a stopped process starts nothing"
    );
    assert_eq!(edge.session_state(&upload).await, "open");

    let (api, _) = process(&edge.harness, &importer, &edge.staging, LIMIT);
    importer.go.add_permits(2);
    let (status, body) = send(
        &api,
        finalize_request(&upload.path, &upload.token, &edge.credential),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(edge.session_state(&upload).await, "finalized");

    edge.harness.cleanup().await.expect("cleanup");
}

/// Each delivery reads the whole archive twice, so only a few run at a time.
#[tokio::test]
async fn the_number_of_running_deliveries_is_bounded() {
    let importer = Importer::start().await;
    let edge = Edge::start(&importer, Duration::from_millis(50)).await;
    for number in 0..MAX_RUNNING {
        let upload = edge
            .upload(&format!("run-{number}"), &archive(CHUNK), CHUNK)
            .await;
        assert_running(&edge.finalize(&upload).await);
    }

    let upload = edge.upload("one-more", &archive(CHUNK), CHUNK).await;
    let (status, body) = edge.finalize(&upload).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "platform.limit.overloaded", "{body}");
    assert_eq!(body["retryable"], true);

    edge.harness.cleanup().await.expect("cleanup");
}

impl Edge {
    async fn cancel(&self, upload: &Upload) -> (StatusCode, serde_json::Value) {
        let path = format!("/v1/operations/{}/cancel", upload.operation());
        self.call("POST", &path, Body::empty()).await
    }

    async fn call(&self, method: &str, path: &str, body: Body) -> (StatusCode, serde_json::Value) {
        let request = http::Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {}", self.credential))
            .header("content-type", "application/json")
            .body(body)
            .expect("a request");
        tokio::time::timeout(LIMIT, send(&self.api, request))
            .await
            .expect("an answer in time")
    }

    async fn is_cancellable(&self, upload: &Upload) -> bool {
        let path = format!("/v1/operations/{}", upload.operation());
        let (status, body) = self.call("GET", &path, Body::empty()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["cancellable"].as_bool().expect("a flag")
    }

    /// Every way to go on with the upload says that its operation was cancelled.
    async fn assert_upload_is_over(&self, upload: &Upload, bytes: &[u8]) {
        let session = format!("{}/{}", upload.path, upload.token);
        let open = serde_json::json!({
            "declared_size_bytes": bytes.len(),
            "media_type": "application/zip",
            "digest": { "algorithm": "sha256", "hex": sha256_hex(bytes) },
            "chunk_size_bytes": CHUNK,
        });
        let finalize = serde_json::json!({ "resumption_token": upload.token });
        for (method, path, body) in [
            ("PUT", format!("{session}/chunks/1"), Body::from("x")),
            ("GET", format!("{session}/status"), Body::empty()),
            (
                "POST",
                format!("{session}/finalize"),
                Body::from(finalize.to_string()),
            ),
            ("POST", upload.path.clone(), Body::from(open.to_string())),
        ] {
            let (status, body) = self.call(method, &path, body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{method} {path}: {body}");
            assert_eq!(body["code"], "platform.ai_archive.cancelled", "{path}");
            assert_eq!(body["retryable"], false);
        }
    }

    async fn sessions(&self) -> i64 {
        sqlx::query_scalar("select count(*) from operations.upload_transfers")
            .fetch_one(self.harness.pool())
            .await
            .expect("a count")
    }

    async fn cancel_commands(&self) -> i64 {
        sqlx::query_scalar(
            "select count(*) from operations.outbox
              where subject = 'cmd.platform.operation.cancel_requested.v1'",
        )
        .fetch_one(self.harness.pool())
        .await
        .expect("a count")
    }
}

impl Upload {
    fn operation(&self) -> &str {
        self.path
            .trim_end_matches("/uploads")
            .rsplit('/')
            .next()
            .expect("the operation in the path")
    }
}

/// Until the delivery starts, only Platform works on the import, so Platform ends it, and no command
/// goes to the importer.
#[tokio::test]
async fn a_cancel_during_the_upload_ends_the_import() {
    let mut importer = Importer::start().await;
    let edge = Edge::start(&importer, LIMIT).await;
    let bytes = archive(3 * CHUNK);
    let upload = edge.upload("stop", &bytes, CHUNK).await;
    assert!(edge.is_cancellable(&upload).await);

    let (status, body) = edge.cancel(&upload).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "cancelled", "{body}");
    assert_eq!(body["cancellable"], false);
    assert_eq!(edge.cancel_commands().await, 0);
    assert_eq!(edge.sessions().await, 0);
    assert!(!edge.directory(&upload).exists());

    edge.assert_upload_is_over(&upload, &bytes).await;
    assert_eq!(edge.sessions().await, 0);
    assert!(importer.began.try_recv().is_err(), "no delivery");

    let (status, body) = edge.cancel(&upload).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Another device of the user learns nothing about the import.
    let other = seed_device(edge.harness.pool()).await;
    let other = device_credential(&edge.api, other).await;
    let (status, _) = edge.finalize_as(&upload, &other).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    edge.harness.cleanup().await.expect("cleanup");
}

/// The same archive under a new key is a new import, also while bytes of the cancelled one still lie
/// in the staging.
#[tokio::test]
async fn the_same_archive_can_be_sent_again_after_a_cancel() {
    let mut importer = Importer::start().await;
    importer.go.add_permits(1);
    let edge = Edge::start(&importer, LIMIT).await;
    let bytes = archive(2 * CHUNK);
    let first = edge.upload("round-1", &bytes, CHUNK).await;
    let (status, body) = edge.cancel(&first).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let left = edge.directory(&first);
    std::fs::create_dir(&left).expect("a directory that was not removed");
    std::fs::write(left.join("0.chunk"), &bytes[..CHUNK]).expect("a chunk that stays");

    let second = edge.upload("round-2", &bytes, CHUNK).await;
    assert_ne!(second.operation(), first.operation());
    assert_ne!(second.token, first.token);
    let (status, body) = edge.finalize(&second).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"], "stored");
    assert_eq!(importer.wait_until_it_ended().await, (bytes.len(), true));

    // The first one stays cancelled, and its own rest changes nothing.
    edge.assert_upload_is_over(&first, &bytes).await;
    assert!(left.exists(), "the reaper removes it later");

    edge.harness.cleanup().await.expect("cleanup");
}

/// An importer that got one byte decides itself, so Platform records the request and tells it. The
/// upload stays, because a delivery that failed can be repeated.
#[tokio::test]
async fn a_cancel_after_the_delivery_began_goes_to_the_importer() {
    let mut importer = Importer::start().await;
    importer.answer.store(503, Ordering::SeqCst);
    let edge = Edge::start(&importer, Duration::from_millis(50)).await;
    let upload = edge.upload("late", &archive(CHUNK), CHUNK).await;
    assert_running(&edge.finalize(&upload).await);
    importer.wait_until_it_began().await;

    assert!(edge.is_cancellable(&upload).await);
    let (status, body) = edge.cancel(&upload).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "accepted", "{body}");
    assert_eq!(edge.cancel_commands().await, 1);

    // A delivery that failed can have left something at the importer.
    importer.go.add_permits(1);
    importer.wait_until_it_ended().await;
    assert!(edge.is_cancellable(&upload).await);
    assert_eq!(edge.session_state(&upload).await, "open");
    assert!(edge.directory(&upload).exists());

    edge.harness.cleanup().await.expect("cleanup");
}

/// Wait until `count` sessions of the test database wait for a lock.
async fn wait_for_waiters(connection: &mut sqlx::PgConnection, count: i64) {
    tokio::time::timeout(LIMIT, async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "select count(*) from pg_stat_activity
                  where datname = current_database() and wait_event_type = 'Lock'",
            )
            .fetch_one(&mut *connection)
            .await
            .expect("a count");
            if waiting >= count {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the statements wait for the row");
}

/// A cancel and the start of the delivery at the same time. The first one at the row wins, and the
/// other one sees it.
async fn race(cancel_is_first: bool) {
    let mut importer = Importer::start().await;
    importer.go.add_permits(1);
    let edge = Edge::start(&importer, LIMIT).await;
    let upload = edge.upload("race", &archive(CHUNK), CHUNK).await;
    // The pool of a test has two connections, and the two racers need both.
    let mut connection = sqlx::PgConnection::connect(&edge.harness.url())
        .await
        .expect("a connection");
    let mut row = connection.begin().await.expect("a transaction");
    sqlx::query("select 1 from operations.operations for update")
        .execute(&mut *row)
        .await
        .expect("the row");

    let after = |is_first: bool| {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let mut sender = Some(sender);
        if is_first {
            sender.take().expect("a sender").send(()).expect("a waiter");
        }
        (sender, receiver)
    };
    let (cancel_may, cancel_waits) = after(cancel_is_first);
    let (finalize_may, finalize_waits) = after(!cancel_is_first);
    let (cancelled, finalized, ()) = tokio::join!(
        async {
            cancel_waits.await.expect("the turn of the cancel");
            edge.cancel(&upload).await
        },
        async {
            finalize_waits.await.expect("the turn of the finalize");
            edge.finalize(&upload).await
        },
        async {
            wait_for_waiters(&mut row, 1).await;
            for second in [cancel_may, finalize_may].into_iter().flatten() {
                second.send(()).expect("the second one waits");
            }
            wait_for_waiters(&mut row, 2).await;
            row.rollback().await.expect("the row is free");
        },
    );

    if cancel_is_first {
        assert_eq!(cancelled.0, StatusCode::OK, "{}", cancelled.1);
        assert_eq!(cancelled.1["status"], "cancelled");
        assert_eq!(finalized.0, StatusCode::CONFLICT, "{}", finalized.1);
        assert_eq!(finalized.1["code"], "platform.ai_archive.cancelled");
        assert!(importer.began.try_recv().is_err(), "no byte went out");
        assert!(!edge.directory(&upload).exists());
    } else {
        assert_eq!(finalized.0, StatusCode::OK, "{}", finalized.1);
        assert_eq!(cancelled.0, StatusCode::ACCEPTED, "{}", cancelled.1);
        assert_ne!(cancelled.1["status"], "cancelled");
        assert_eq!(edge.cancel_commands().await, 1);
        assert_eq!(edge.session_state(&upload).await, "finalized");
    }
    connection.close().await.expect("the connection ends");
    edge.harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_cancel_before_the_start_of_the_delivery_wins() {
    race(true).await;
}

#[tokio::test]
async fn a_start_of_the_delivery_before_the_cancel_wins() {
    race(false).await;
}

/// The chunk that is on its way during a cancel leaves nothing behind.
#[tokio::test]
async fn a_chunk_that_loses_against_a_cancel_leaves_no_bytes() {
    let importer = Importer::start().await;
    let edge = Edge::start(&importer, LIMIT).await;
    let bytes = archive(2 * CHUNK);
    let (_, path, token) = prepare_and_open(
        &edge.api,
        &edge.credential,
        "chunk",
        &sha256_hex(&bytes),
        bytes.len(),
        u32::try_from(CHUNK).expect("a chunk size"),
    )
    .await;
    let upload = Upload { path, token };

    let mut connection = sqlx::PgConnection::connect(&edge.harness.url())
        .await
        .expect("a connection");
    let mut cancel = connection.begin().await.expect("a transaction");
    for statement in [
        "update operations.operations set status = 'cancelled', terminated_at = now(),
                status_changed_at = greatest(now(), accepted_at)",
        "delete from operations.upload_transfers",
    ] {
        sqlx::query(statement)
            .execute(&mut *cancel)
            .await
            .expect("the cancel");
    }
    let chunk = format!("{}/{}/chunks/0", upload.path, upload.token);
    let first = bytes.get(..CHUNK).expect("the first chunk").to_vec();
    let ((status, body), ()) = tokio::join!(edge.call("PUT", &chunk, Body::from(first)), async {
        wait_for_waiters(&mut cancel, 1).await;
        cancel.commit().await.expect("the cancel is stored");
    });
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "platform.ai_archive.cancelled");
    assert!(!edge.directory(&upload).exists());

    connection.close().await.expect("the connection ends");
    edge.harness.cleanup().await.expect("cleanup");
}
