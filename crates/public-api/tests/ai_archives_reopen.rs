//! What opening an upload session again does to a session that is dead, live, delivered or expired
//! (XR-021 CONTRACTS.md R5-04 rule 5).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode};
use platform_persistence::test_support::TestDatabase;
use tokio::sync::mpsc;

mod support;

use support::{
    app, device_credential, finalize_request, now, open_session, prepare_and_open, put_chunk,
    receipt_stub, seed_device, send, sha256_hex, state,
};

/// Two chunks: one full and one of a single byte.
fn archive() -> Vec<u8> {
    let mut bytes = vec![b'a'; 65_536];
    bytes.push(b'z');
    bytes
}

const WRONG_DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// An Edge with a private staging root, one device and a receiver that accepts everything.
struct Edge {
    harness: TestDatabase,
    api: Router,
    credential: String,
    staging: PathBuf,
    receipts: mpsc::Receiver<support::Observation>,
    stub: tokio::task::JoinHandle<()>,
}

impl Edge {
    async fn start() -> Self {
        let (sender, receipts) = mpsc::channel(4);
        let (address, stub) = receipt_stub(sender).await;
        let harness = TestDatabase::create().await.expect("a test database");
        let device_id = seed_device(harness.pool()).await;
        let staging = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/archive-staging-tests")
            .join(uuid::Uuid::now_v7().simple().to_string());
        std::fs::create_dir_all(&staging).expect("a staging root");
        let mut api_state = state(&harness, address);
        api_state.archive_staging_root = Arc::new(staging.clone());
        let api = app(api_state);
        let credential = device_credential(&api, device_id).await;
        Self {
            harness,
            api,
            credential,
            staging,
            receipts,
            stub,
        }
    }

    /// Prepare and open an upload of `archive()` that declares `digest`, then send both chunks.
    async fn upload(&self, key: &str, digest: &str) -> (String, String) {
        let bytes = archive();
        let (_, uploads_path, token) = prepare_and_open(
            &self.api,
            &self.credential,
            key,
            digest,
            bytes.len(),
            65_536,
        )
        .await;
        for (index, chunk) in bytes.chunks(65_536).enumerate() {
            let status = put_chunk(
                &self.api,
                &self.credential,
                &uploads_path,
                &token,
                u32::try_from(index).expect("an index"),
                chunk.to_vec(),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        (uploads_path, token)
    }

    async fn reopen(&self, uploads_path: &str, digest: &str) -> (StatusCode, serde_json::Value) {
        open_session(
            &self.api,
            &self.credential,
            uploads_path,
            digest,
            archive().len(),
            65_536,
            "application/zip",
        )
        .await
    }

    async fn status_of(&self, uploads_path: &str, token: &str) -> StatusCode {
        let request = Request::builder()
            .method("GET")
            .uri(format!("{uploads_path}/{token}/status"))
            .header("authorization", format!("Bearer {}", self.credential))
            .body(Body::empty())
            .expect("a status request");
        send(&self.api, request).await.0
    }

    async fn finish(self) {
        self.stub.abort();
        let _ = std::fs::remove_dir_all(&self.staging);
        self.harness.cleanup().await.expect("cleanup");
    }
}

#[tokio::test]
async fn a_reopen_after_a_digest_mismatch_mints_a_new_session() {
    let edge = Edge::start().await;
    let (uploads_path, old) = edge.upload("reopen-mismatch", WRONG_DIGEST).await;
    let (status, outcome) = send(
        &edge.api,
        finalize_request(&uploads_path, &old, &edge.credential),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(outcome["outcome"], "digest_mismatch");
    assert!(
        edge.staging.join(&old).is_dir(),
        "a digest mismatch leaves the chunks on disk"
    );

    let (status, reopened) = edge.reopen(&uploads_path, WRONG_DIGEST).await;

    assert_eq!(status, StatusCode::CREATED, "{reopened}");
    let new = reopened["resumption_token"]
        .as_str()
        .expect("a token")
        .to_owned();
    assert_ne!(new, old, "a failed session is replaced, not replayed");
    assert!(
        !edge.staging.join(&old).exists(),
        "the old directory is gone"
    );
    assert!(edge.staging.join(&new).is_dir(), "the new one exists");
    assert_eq!(
        edge.status_of(&uploads_path, &old).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(edge.status_of(&uploads_path, &new).await, StatusCode::OK);
    edge.finish().await;
}

#[tokio::test]
async fn an_open_unexpired_session_replays_its_token() {
    let edge = Edge::start().await;
    let (uploads_path, token) = edge.upload("reopen-open", WRONG_DIGEST).await;

    let (status, reopened) = edge.reopen(&uploads_path, WRONG_DIGEST).await;

    assert_eq!(status, StatusCode::CREATED, "{reopened}");
    assert_eq!(reopened["resumption_token"], token);
    assert!(edge.staging.join(&token).is_dir(), "its chunks are kept");
    edge.finish().await;
}

#[tokio::test]
async fn a_finalized_session_replays_its_token_and_finalize_returns_the_stored_completion() {
    let mut edge = Edge::start().await;
    let digest = sha256_hex(&archive());
    let (uploads_path, token) = edge.upload("reopen-finalized", &digest).await;
    let (status, completed) = send(
        &edge.api,
        finalize_request(&uploads_path, &token, &edge.credential),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["outcome"], "stored");
    edge.receipts.recv().await.expect("one delivery");

    let (status, reopened) = edge.reopen(&uploads_path, &digest).await;

    assert_eq!(status, StatusCode::CREATED, "{reopened}");
    assert_eq!(reopened["resumption_token"], token);
    let (status, again) = send(
        &edge.api,
        finalize_request(&uploads_path, &token, &edge.credential),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again, completed, "the stored completion is returned");
    edge.finish().await;
}

/// Whatever the importer said about an import that has ended would be lost, so its device learns at
/// the open that this operation takes no archive any more.
#[tokio::test]
async fn an_ended_import_opens_no_new_session() {
    let edge = Edge::start().await;
    let pool = edge.harness.pool();
    for (end, code) in [
        ("stale", Some("platform.ai_archive.ended")),
        ("succeeded", Some("platform.ai_archive.ended")),
        ("partially_succeeded", Some("platform.ai_archive.ended")),
        ("cancelled", Some("platform.ai_archive.cancelled")),
        ("running", None),
    ] {
        let (uploads_path, old) = edge.upload(&format!("reopen-{end}"), WRONG_DIGEST).await;
        sqlx::query(
            "update operations.upload_transfers
                set opened_at = now() - interval '25 hours', expires_at = now() - interval '1 hour'",
        )
        .execute(pool)
        .await
        .expect("an expired session");
        if end == "stale" {
            let day = jiff::SignedDuration::from_hours(24);
            let later = now() + day + day;
            let report = platform_operations::reconcile::run_once(pool, day, 100, later)
                .await
                .expect("a pass of the reaper");
            assert_eq!(report.reconciled, 1);
        } else {
            sqlx::query(
                "update operations.operations
                    set status = $1, terminated_at = case when $1 = 'running' then null else now() end
                  where status = 'accepted'",
            )
            .bind(end)
            .execute(pool)
            .await
            .expect("the state of the operation");
        }

        let (status, body) = edge.reopen(&uploads_path, WRONG_DIGEST).await;

        let sessions: i64 = sqlx::query_scalar("select count(*) from operations.upload_transfers")
            .fetch_one(pool)
            .await
            .expect("a count");
        let directories = std::fs::read_dir(&edge.staging)
            .expect("the staging root")
            .count();
        assert!(!edge.staging.join(&old).exists(), "{end}");
        if let Some(code) = code {
            assert_eq!(status, StatusCode::CONFLICT, "{end}: {body}");
            assert_eq!(body["code"], code, "{end}");
            assert_eq!(body["retryable"], false, "{end}");
            assert_eq!((sessions, directories), (0, 0), "{end}");
        } else {
            assert_eq!(status, StatusCode::CREATED, "{end}: {body}");
            assert_eq!((sessions, directories), (1, 1), "{end}");
        }
    }
    edge.finish().await;
}

#[tokio::test]
async fn an_expired_session_is_replaced() {
    let edge = Edge::start().await;
    let (uploads_path, old) = edge.upload("reopen-expired", WRONG_DIGEST).await;
    sqlx::query(
        "update operations.upload_transfers
            set opened_at = now() - interval '25 hours', expires_at = now() - interval '1 hour'
          where resumption_token = $1",
    )
    .bind(&old)
    .execute(edge.harness.pool())
    .await
    .expect("an expired session");

    let (status, reopened) = edge.reopen(&uploads_path, WRONG_DIGEST).await;

    assert_eq!(status, StatusCode::CREATED, "{reopened}");
    let new = reopened["resumption_token"].as_str().expect("a token");
    assert_ne!(new, old);
    assert!(!edge.staging.join(&old).exists());
    assert!(edge.staging.join(new).is_dir());
    edge.finish().await;
}

/// A slow upload keeps its session while chunks arrive, and no session lives longer than a week.
#[tokio::test]
async fn an_accepted_chunk_extends_its_session_up_to_a_week() {
    let edge = Edge::start().await;
    let bytes = archive();
    let mut left = Vec::new();
    for (key, age) in [("slow", "23 hours 50 minutes"), ("week", "6 days 23 hours")] {
        let (_, path, token) = prepare_and_open(
            &edge.api,
            &edge.credential,
            key,
            WRONG_DIGEST,
            bytes.len(),
            65_536,
        )
        .await;
        sqlx::query(
            "update operations.upload_transfers
                set opened_at = now() - $2::text::interval, expires_at = now() + interval '10 minutes'
              where resumption_token = $1",
        )
        .bind(&token)
        .bind(age)
        .execute(edge.harness.pool())
        .await
        .expect("an old session");
        // The same chunk again is no progress, so it adds nothing.
        for _ in 0..2 {
            let status = put_chunk(
                &edge.api,
                &edge.credential,
                &path,
                &token,
                0,
                bytes[..65_536].to_vec(),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        let hours: f64 = sqlx::query_scalar(
            "select (extract(epoch from expires_at - now()) / 3600)::float8
               from operations.upload_transfers where resumption_token = $1",
        )
        .bind(&token)
        .fetch_one(edge.harness.pool())
        .await
        .expect("the expiry");
        left.push(hours.round());
    }

    assert_eq!(left, [24.0, 1.0], "hours that are left");
    edge.finish().await;
}

/// The agent makes its key from the digest of the archive, so it always repeats the same one. When
/// the answer to its prepare was lost for longer than the window, the archive must still arrive.
#[tokio::test]
async fn a_prepare_after_the_window_is_a_new_operation() {
    let harness = TestDatabase::create().await.expect("a test database");
    let device_id = seed_device(harness.pool()).await;
    let mut api_state = state(&harness, "127.0.0.1:9".parse().expect("an address"));
    let mut routes = api_state.gateway.routes().clone();
    let mut claude = routes["chatgpt"].clone();
    claude.prefix = "/v1/claude".to_owned();
    routes.insert("claude".to_owned(), claude);
    api_state.gateway =
        platform_public_api::gateway::Gateway::from_config(&platform_core::config::GatewayConfig {
            routes,
            ..platform_core::config::GatewayConfig::default()
        });
    api_state.health.set_archive_receipt_ready("claude", true);
    api_state.health.set_archive_report_ready("claude", true);
    let api = app(api_state);
    let credential = device_credential(&api, device_id).await;
    let digest = "ab".repeat(32);
    let prepare = |provider: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/v1/ai-archives/{provider}"))
            .header("authorization", format!("Bearer {credential}"))
            .header("idempotency-key", "one")
            .header("content-type", "application/json")
            .body(Body::from(format!(
                r#"{{"sha256":"{digest}","byte_size":65537}}"#
            )))
            .expect("a prepare request")
    };
    let (status, first) = send(&api, prepare("chatgpt")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");

    // The other provider is another route of the same kind, so the key is taken there.
    let (status, taken) = send(&api, prepare("claude")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{taken}");
    assert_eq!(taken["code"], "platform.request.idempotency_conflict");

    // Nobody works on the first operation, so the reaper ends it, once.
    let later = now() + jiff::SignedDuration::from_hours(25);
    let day = jiff::SignedDuration::from_hours(24);
    for ended in [1, 0] {
        let report = platform_operations::reconcile::run_once(harness.pool(), day, 8, later)
            .await
            .expect("a pass");
        assert_eq!(report.reconciled, ended);
    }

    sqlx::query(
        "update operations.idempotency_records
            set reserved_at = reserved_at - interval '1 day',
                completed_at = completed_at - interval '1 day',
                expires_at = expires_at - interval '1 day'",
    )
    .execute(harness.pool())
    .await
    .expect("an older key");
    let (second, _, _) = prepare_and_open(&api, &credential, "one", &digest, 65_537, 65_536).await;
    assert_ne!(first["operation_id"], second.as_str());
    harness.cleanup().await.expect("cleanup");
}
