//! Edge takes an archive only when the staging volume holds it, next to the archives that are still
//! on their way.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::archives::staging::STAGING_RESERVE_BYTES;

mod support;

use support::{app, device_credential, open_session, put_chunk, seed_device, send, state};

const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CHUNK: usize = 65_536;
const ARCHIVE: usize = CHUNK + 1;
/// The chunks and the copy that the importer stores on the same volume.
const ROOM: u64 = 2 * (ARCHIVE as u64);

/// An Edge whose staging volume has as many free bytes as the test says.
struct Edge {
    harness: TestDatabase,
    api: Router,
    credential: String,
    free: Arc<AtomicU64>,
    _staging: tempfile::TempDir,
}

impl Edge {
    async fn start(free: u64) -> Self {
        let harness = TestDatabase::create().await.expect("a test database");
        let device_id = seed_device(harness.pool()).await;
        let staging = tempfile::tempdir().expect("a staging root");
        let free = Arc::new(AtomicU64::new(free));
        let probe = Arc::clone(&free);
        let mut api_state = state(&harness, "127.0.0.1:9".parse().expect("an address"));
        api_state.archive_staging_root = Arc::new(staging.path().to_owned());
        api_state.archive_free_bytes =
            Arc::new(move |_: &Path| match probe.load(Ordering::Acquire) {
                u64::MAX => Err(std::io::Error::other("statvfs failed")),
                bytes => Ok(bytes),
            });
        let api = app(api_state);
        let credential = device_credential(&api, device_id).await;
        Self {
            harness,
            api,
            credential,
            free,
            _staging: staging,
        }
    }

    fn set_free(&self, bytes: u64) {
        self.free.store(bytes, Ordering::Release);
    }

    async fn prepare(&self, key: &str) -> (StatusCode, serde_json::Value) {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/ai-archives/chatgpt")
            .header("authorization", format!("Bearer {}", self.credential))
            .header("idempotency-key", key)
            .header("content-type", "application/json")
            .body(Body::from(format!(
                r#"{{"sha256":"{DIGEST}","byte_size":{ARCHIVE}}}"#
            )))
            .expect("a prepare request");
        send(&self.api, request).await
    }

    /// Prepare with room to spare and return the uploads path.
    async fn prepared(&self, key: &str) -> String {
        let (status, body) = self.prepare(key).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        body["upload_path"].as_str().expect("a path").to_owned()
    }

    async fn open(&self, uploads_path: &str) -> (StatusCode, serde_json::Value) {
        let chunk = u32::try_from(CHUNK).expect("a chunk size");
        open_session(
            &self.api,
            &self.credential,
            uploads_path,
            DIGEST,
            ARCHIVE,
            chunk,
            "application/zip",
        )
        .await
    }

    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select count(*) from operations.{table}"
        )))
        .fetch_one(self.harness.pool())
        .await
        .expect("a count")
    }
}

fn assert_storage_full(answer: &(StatusCode, serde_json::Value)) {
    assert_eq!(answer.0, StatusCode::SERVICE_UNAVAILABLE, "{}", answer.1);
    assert_eq!(answer.1["code"], "platform.ai_archive.storage_full");
    assert_eq!(answer.1["retryable"], true);
}

/// The size of the archive decides, not the largest size that Edge accepts. A refusal leaves nothing
/// behind, so the same request succeeds when there is room.
#[tokio::test]
async fn a_prepare_needs_room_for_the_declared_size() {
    let edge = Edge::start(STAGING_RESERVE_BYTES + ROOM - 1).await;

    assert_storage_full(&edge.prepare("room-1").await);
    assert_eq!(edge.count("operations").await, 0);

    edge.set_free(u64::MAX);
    assert_storage_full(&edge.prepare("room-1").await);

    edge.set_free(STAGING_RESERVE_BYTES + ROOM);
    let first = edge.prepared("room-1").await;
    // A repeat of an accepted preparation takes no new room.
    edge.set_free(0);
    assert_eq!(edge.prepared("room-1").await, first);

    edge.harness.cleanup().await.expect("cleanup");
}

/// Two archives that fit alone and not together: the second one waits, and the first one goes on.
#[tokio::test]
async fn an_open_transfer_keeps_its_room() {
    let edge = Edge::start(STAGING_RESERVE_BYTES + ROOM).await;
    let first = edge.prepared("room-1").await;
    let second = edge.prepared("room-2").await;

    let (status, opened) = edge.open(&first).await;
    assert_eq!(status, StatusCode::CREATED, "{opened}");
    assert_storage_full(&edge.open(&second).await);
    assert_storage_full(&edge.prepare("room-3").await);
    let (status, again) = edge.open(&first).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(again["resumption_token"], opened["resumption_token"]);

    // A stored chunk is no longer free space, so it is not counted twice.
    let token = opened["resumption_token"].as_str().expect("a token");
    let stored = put_chunk(
        &edge.api,
        &edge.credential,
        &first,
        token,
        0,
        vec![b'a'; CHUNK],
    )
    .await;
    assert_eq!(stored, StatusCode::OK);
    let left = ROOM - CHUNK as u64;
    edge.set_free(STAGING_RESERVE_BYTES + left + ROOM - 1);
    assert_storage_full(&edge.open(&second).await);
    edge.set_free(STAGING_RESERVE_BYTES + left + ROOM);
    let (status, body) = edge.open(&second).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    edge.harness.cleanup().await.expect("cleanup");
}

/// Two transfers that open at the same moment cannot both take the last room.
#[tokio::test]
async fn two_simultaneous_opens_do_not_share_one_room() {
    let edge = Edge::start(STAGING_RESERVE_BYTES + ROOM).await;
    let mut paths = Vec::new();
    for number in 0..8 {
        paths.push(edge.prepared(&format!("room-{number}")).await);
    }

    let answers = futures_util::future::join_all(paths.iter().map(|path| edge.open(path))).await;

    let opened = answers
        .iter()
        .filter(|(status, _)| *status == StatusCode::CREATED)
        .count();
    assert_eq!(opened, 1, "{answers:?}");
    assert_eq!(edge.count("ai_archive_transfers").await, 1);

    edge.harness.cleanup().await.expect("cleanup");
}

/// A transfer that is over holds no room.
#[tokio::test]
async fn a_dead_transfer_holds_no_room() {
    let edge = Edge::start(STAGING_RESERVE_BYTES + ROOM).await;
    let first = edge.prepared("room-1").await;
    let second = edge.prepared("room-2").await;
    let third = edge.prepared("room-3").await;
    assert_eq!(edge.open(&first).await.0, StatusCode::CREATED);
    assert_storage_full(&edge.open(&second).await);

    sqlx::query("update operations.ai_archive_transfers set session_state = 'failed'")
        .execute(edge.harness.pool())
        .await
        .expect("a failed transfer");
    assert_eq!(edge.open(&second).await.0, StatusCode::CREATED);
    assert_storage_full(&edge.open(&third).await);

    sqlx::query(
        "update operations.ai_archive_transfers
            set opened_at = now() - interval '2 days', expires_at = now() - interval '1 day'",
    )
    .execute(edge.harness.pool())
    .await
    .expect("an expired transfer");
    assert_eq!(edge.open(&third).await.0, StatusCode::CREATED);

    edge.harness.cleanup().await.expect("cleanup");
}
