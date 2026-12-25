//! Capturing a file that a client sends in chunks (`docs/specs/file-capture.md`).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode};
use platform_identity::SessionKind;
use platform_persistence::test_support::TestDatabase;
use platform_public_api::archives::reaper::SweepLimits;
use platform_public_api::capture_files::store::FileStore;
use platform_public_api::capture_files::sweep::sweep_files;
use uuid::Uuid;

mod common_session;

use common_session::{AUDIENCE, CREDENTIAL, app, now, seed_session, send, state};

const CHUNK: usize = 65_536;
const LIMIT: u64 = 50 * 1_048_576;

/// Edge with a staging root and a blob root of its own.
struct Edge {
    harness: TestDatabase,
    directory: tempfile::TempDir,
    store: Arc<FileStore>,
    app: Router,
    user: Uuid,
}

impl Edge {
    async fn new(kind: SessionKind) -> Self {
        let harness = TestDatabase::create().await.expect("a test database");
        let directory = tempfile::tempdir().expect("a directory");
        let root = directory.path().join("blobs");
        std::fs::create_dir(&root).expect("a blob root");
        let store = Arc::new(FileStore::new(root));
        let user = seed_session(harness.pool(), CREDENTIAL, AUDIENCE, kind).await;
        let mut state = state(&harness);
        state.archive_staging_root = Arc::new(directory.path().join("staging"));
        state.archive_free_bytes = Arc::new(|_| Ok(u64::MAX));
        state.capture_files = Some(Arc::clone(&store));
        Self {
            app: app(state),
            harness,
            directory,
            store,
            user,
        }
    }

    fn published(&self, digest: &str) -> PathBuf {
        let (prefix, rest) = digest.split_at(2);
        self.directory
            .path()
            .join("blobs/sha256")
            .join(prefix)
            .join(rest)
    }

    async fn count(&self, table: &str) -> i64 {
        let statement = format!("select count(*) from operations.{table}");
        sqlx::query_scalar(sqlx::AssertSqlSafe(statement))
            .fetch_one(self.harness.pool())
            .await
            .expect("a count")
    }

    async fn open(
        &self,
        key: &str,
        declaration: &serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        open(&self.app, CREDENTIAL, key, declaration).await
    }

    /// Send `bytes` up to the finalize, with the declaration that they deserve.
    async fn upload(&self, credential: &str, key: &str, bytes: &[u8]) -> String {
        let (status, opened) = open(&self.app, credential, key, &declaration(bytes)).await;
        assert_eq!(status, StatusCode::CREATED, "{opened}");
        let token = opened["resumption_token"]
            .as_str()
            .expect("a token")
            .to_owned();
        for (index, chunk) in bytes.chunks(CHUNK).enumerate() {
            let path = format!("/v1/captures/files/{token}/chunks/{index}");
            let (status, receipt) = call(&self.app, credential, "PUT", &path, chunk.to_vec()).await;
            assert_eq!(status, StatusCode::OK, "{receipt}");
        }
        token
    }

    async fn finalize(&self, credential: &str, token: &str) -> (StatusCode, serde_json::Value) {
        let body = serde_json::json!({ "resumption_token": token }).to_string();
        let path = format!("/v1/captures/files/{token}/finalize");
        call(&self.app, credential, "POST", &path, body.into_bytes()).await
    }

    async fn end(&self, operation: Uuid, at: jiff::Timestamp) {
        let at = time::OffsetDateTime::from_unix_timestamp_nanos(at.as_nanosecond()).unwrap();
        sqlx::query(
            "update operations.operations
                set status = 'running', status_changed_at = $2 where operation_id = $1",
        )
        .bind(operation)
        .bind(at)
        .execute(self.harness.pool())
        .await
        .expect("a running operation");
        sqlx::query(
            "update operations.operations
                set status = 'succeeded', status_changed_at = $2, terminated_at = $2
              where operation_id = $1",
        )
        .bind(operation)
        .bind(at)
        .execute(self.harness.pool())
        .await
        .expect("an ended operation");
    }

    async fn sweep(&self, at: jiff::Timestamp) -> u64 {
        sweep_files(
            self.harness.pool(),
            &self.store,
            at,
            &SweepLimits::default(),
        )
        .await
        .expect("a sweep")
    }
}

fn pdf(size: usize) -> Vec<u8> {
    let mut bytes = b"%PDF-1.7\n".to_vec();
    bytes.extend((0..size).map(|index| u8::try_from(index % 251).unwrap()));
    bytes
}

fn digest(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes);
    digest.as_ref().iter().fold(String::new(), |mut hex, byte| {
        write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
        hex
    })
}

fn declaration(bytes: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "declared_size_bytes": bytes.len(),
        "media_type": "application/pdf",
        "digest": {"algorithm": "sha256", "hex": digest(bytes)},
        "chunk_size_bytes": CHUNK,
    })
}

fn operation_of(body: &serde_json::Value) -> Uuid {
    body["operation_id"]
        .as_str()
        .and_then(|value| value.parse().ok())
        .expect("an operation id")
}

async fn call(
    app: &Router,
    credential: &str,
    method: &str,
    path: &str,
    body: Vec<u8>,
) -> (StatusCode, serde_json::Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {credential}"))
        .body(Body::from(body))
        .expect("a request");
    send(app, request).await
}

async fn open(
    app: &Router,
    credential: &str,
    key: &str,
    declaration: &serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/v1/captures/files")
        .header("authorization", format!("Bearer {credential}"))
        .header("idempotency-key", key)
        .body(Body::from(declaration.to_string()))
        .expect("a request");
    send(app, request).await
}

/// The mode bits of `path`, and the group when it is the one of the blob root.
fn mode(path: &Path) -> u32 {
    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[tokio::test]
async fn a_file_becomes_one_capture_that_names_its_bytes() {
    let edge = Edge::new(SessionKind::Device).await;
    let bytes = pdf(150_000);
    let token = edge.upload(CREDENTIAL, "file-1", &bytes).await;

    let (status, view) = call(
        &edge.app,
        CREDENTIAL,
        "GET",
        &format!("/v1/captures/files/{token}/status"),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(edge.count("operations").await, 0, "nothing is captured yet");

    let (status, accepted) = edge.finalize(CREDENTIAL, &token).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    assert_eq!(accepted["status"], "accepted");
    let operation = operation_of(&accepted);

    let (subject, command): (String, serde_json::Value) =
        sqlx::query_as("select subject, payload from operations.outbox where operation_id = $1")
            .bind(operation)
            .fetch_one(edge.harness.pool())
            .await
            .expect("the command");
    assert_eq!(subject, "cmd.content.capture.requested.v1");
    assert_eq!(command["tenant_id"], format!("user:{}", edge.user));
    assert_eq!(
        command["payload"]["blob"],
        serde_json::json!({
            "owner_service": "ratatoskr-platform",
            "digest": {"algorithm": "sha256", "hex": digest(&bytes)},
            "media_type": "application/pdf",
            "length_bytes": bytes.len(),
        })
    );
    let published = edge.published(&digest(&bytes));
    assert_eq!(std::fs::read(&published).expect("the file"), bytes);

    let (status, repeated) = edge.finalize(CREDENTIAL, &token).await;
    assert_eq!(
        (status, operation_of(&repeated)),
        (StatusCode::ACCEPTED, operation)
    );
    let staged = edge.directory.path().join("staging").join(&token);
    assert!(!staged.exists(), "the chunks are gone");
    assert_eq!(edge.count("outbox").await, 1);
    edge.harness.cleanup().await.expect("cleanup");
}

/// The group of the root reads what Edge publishes, whatever umask Edge has. Everything else is
/// private.
#[tokio::test]
async fn only_the_published_file_is_readable_for_the_group() {
    let edge = Edge::new(SessionKind::Browser).await;
    let root = edge.directory.path().join("blobs");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let bytes = pdf(10);
    let token = edge.upload(CREDENTIAL, "modes", &bytes).await;
    let (status, body) = edge.finalize(CREDENTIAL, &token).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    let file = edge.published(&digest(&bytes));
    let group = std::fs::metadata(&root).unwrap().gid();
    assert_eq!(mode(&file), 0o640);
    assert_eq!(std::fs::metadata(&file).unwrap().gid(), group);
    for directory in file.ancestors().skip(1).take(2) {
        assert_eq!(mode(directory), 0o750, "{}", directory.display());
        assert_eq!(std::fs::metadata(directory).unwrap().gid(), group);
    }
    assert_eq!(mode(&root.join("staging")), 0o700);
    edge.harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_declaration_that_no_capture_can_read_is_refused_at_the_opening() {
    let edge = Edge::new(SessionKind::Device).await;
    let mut image = declaration(&pdf(10));
    image["media_type"] = "image/png".into();
    let (status, body) = edge.open("image", &image).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(body["code"], "platform.capture.unsupported_file");

    let mut large = declaration(&pdf(10));
    large["chunk_size_bytes"] = 1_048_576.into();
    large["declared_size_bytes"] = (LIMIT + 1).into();
    let (status, body) = edge.open("large", &large).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    large["declared_size_bytes"] = LIMIT.into();
    let (status, body) = edge.open("large", &large).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let mut empty = declaration(&pdf(10));
    empty["declared_size_bytes"] = 0.into();
    let (status, _) = edge.open("empty", &empty).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(edge.count("upload_transfers").await, 1);
    edge.harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn bytes_that_are_not_the_declared_pdf_make_no_capture() {
    let edge = Edge::new(SessionKind::Device).await;
    let script = b"#!/bin/sh\necho no document\n".to_vec();
    let token = edge.upload(CREDENTIAL, "script", &script).await;
    let (status, body) = edge.finalize(CREDENTIAL, &token).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(body["code"], "platform.capture.unsupported_file");
    let (status, _) = edge.finalize(CREDENTIAL, &token).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "the session has ended");

    let bytes = pdf(10);
    let mut wrong = declaration(&bytes);
    wrong["digest"]["hex"] = "ab".repeat(32).into();
    let (_, opened) = edge.open("wrong", &wrong).await;
    let token = opened["resumption_token"].as_str().expect("a token");
    let path = format!("/v1/captures/files/{token}/chunks/0");
    call(&edge.app, CREDENTIAL, "PUT", &path, bytes).await;
    let (status, body) = edge.finalize(CREDENTIAL, token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["outcome"], "digest_mismatch", "{body}");

    assert_eq!(edge.count("operations").await, 0);
    assert!(!edge.directory.path().join("blobs/sha256").exists());
    let parts = std::fs::read_dir(edge.directory.path().join("blobs/staging")).unwrap();
    assert_eq!(parts.count(), 0, "no copy stays");
    edge.harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_key_makes_one_capture() {
    let edge = Edge::new(SessionKind::Device).await;
    let bytes = pdf(10);
    let token = edge.upload(CREDENTIAL, "one", &bytes).await;
    let (_, again) = edge.open("one", &declaration(&bytes)).await;
    assert_eq!(again["resumption_token"], token.as_str());
    let (status, _) = edge.open("one", &declaration(&pdf(11))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, first) = edge.finalize(CREDENTIAL, &token).await;

    // The session is swept after a day, and the client starts from the beginning.
    sqlx::query("delete from operations.upload_transfers")
        .execute(edge.harness.pool())
        .await
        .expect("a swept session");
    // A phone comes back after up to 30 days, and the key is known for 31.
    sqlx::query(
        "update operations.idempotency_records
            set reserved_at = reserved_at - interval '30 days',
                completed_at = completed_at - interval '30 days',
                expires_at = expires_at - interval '30 days'",
    )
    .execute(edge.harness.pool())
    .await
    .expect("an older key");
    platform_idempotency::collect_expired(edge.harness.pool(), now())
        .await
        .expect("a collection");
    let token = edge.upload(CREDENTIAL, "one", &bytes).await;
    let (status, second) = edge.finalize(CREDENTIAL, &token).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{second}");
    assert_eq!(operation_of(&second), operation_of(&first));
    assert_eq!(edge.count("operations").await, 1);
    edge.harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_session_belongs_to_its_user_and_to_a_client_that_holds_files() {
    let edge = Edge::new(SessionKind::Browser).await;
    let pool = edge.harness.pool();
    seed_session(pool, "another-user", AUDIENCE, SessionKind::Browser).await;
    seed_session(pool, "the-bot", AUDIENCE, SessionKind::TelegramMiniApp).await;
    let bytes = pdf(10);
    let token = edge.upload(CREDENTIAL, "mine", &bytes).await;

    let status_path = format!("/v1/captures/files/{token}/status");
    let chunk_path = format!("/v1/captures/files/{token}/chunks/0");
    for (credential, expected) in [
        ("another-user", StatusCode::NOT_FOUND),
        ("the-bot", StatusCode::FORBIDDEN),
    ] {
        let (status, _) = call(&edge.app, credential, "GET", &status_path, Vec::new()).await;
        assert_eq!(status, expected);
        let (status, _) = call(&edge.app, credential, "PUT", &chunk_path, bytes.clone()).await;
        assert_eq!(status, expected);
        let (status, _) = edge.finalize(credential, &token).await;
        assert_eq!(status, expected);
    }
    let (status, _) = open(&edge.app, "the-bot", "bot", &declaration(&bytes)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    edge.harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_deployment_without_a_root_or_room_takes_no_file() {
    let harness = TestDatabase::create().await.expect("a test database");
    let directory = tempfile::tempdir().expect("a directory");
    seed_session(harness.pool(), CREDENTIAL, AUDIENCE, SessionKind::Device).await;
    let declaration = declaration(&pdf(10));
    let (status, _) = open(&app(state(&harness)), CREDENTIAL, "none", &declaration).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    let mut full = state(&harness);
    full.capture_files = Some(Arc::new(FileStore::new(directory.path().join("blobs"))));
    full.archive_staging_root = Arc::new(directory.path().join("staging"));
    full.archive_free_bytes = Arc::new(|_| Ok(1_073_741_824));
    let (status, body) = open(&app(full), CREDENTIAL, "full", &declaration).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "platform.capture.storage_full");
    assert_eq!(body["retryable"], true);
    harness.cleanup().await.expect("cleanup");
}

/// Two users send the same bytes. The file goes when both captures have ended.
#[tokio::test]
async fn a_file_stays_while_a_capture_needs_it() {
    let edge = Edge::new(SessionKind::Device).await;
    seed_session(
        edge.harness.pool(),
        "second",
        AUDIENCE,
        SessionKind::Browser,
    )
    .await;
    let bytes = pdf(10);
    let mut operations = Vec::new();
    for credential in [CREDENTIAL, "second"] {
        let token = edge.upload(credential, "same", &bytes).await;
        let (status, body) = edge.finalize(credential, &token).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        operations.push(operation_of(&body));
    }
    let file = edge.published(&digest(&bytes));
    let ended = now() + jiff::SignedDuration::from_secs(10);
    let much_later = ended + jiff::SignedDuration::from_hours(3);

    edge.end(operations.remove(0), ended).await;
    edge.sweep(much_later).await;
    assert!(file.exists(), "the second capture still needs it");

    edge.end(operations.remove(0), ended).await;
    edge.sweep(ended + jiff::SignedDuration::from_secs(60))
        .await;
    assert!(
        file.exists(),
        "a capture that just ended keeps it for a while"
    );
    assert_eq!(edge.sweep(much_later).await, 1);
    assert!(!file.exists());
    assert_eq!(edge.count("capture_files").await, 0);
    assert_eq!(edge.sweep(much_later).await, 0);
    edge.harness.cleanup().await.expect("cleanup");
}

/// What a stopped process left has no operation. It goes after an hour.
#[tokio::test]
async fn an_old_file_without_a_capture_is_removed() {
    let edge = Edge::new(SessionKind::Device).await;
    let part = edge.directory.path().join("blobs/staging/left.part");
    let orphan = edge.published(&digest(b"orphan"));
    for path in [&part, &orphan] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"orphan").unwrap();
    }
    assert_eq!(edge.sweep(now()).await, 0, "a capture may be on its way");
    let later = now() + jiff::SignedDuration::from_hours(2);
    assert_eq!(edge.sweep(later).await, 2);
    assert!(!part.exists() && !orphan.exists());
    edge.harness.cleanup().await.expect("cleanup");
}

/// A capture of the same bytes can arrive when a sweep has already chosen the file.
#[tokio::test]
async fn a_capture_that_overtakes_the_sweep_keeps_its_file() {
    let edge = Edge::new(SessionKind::Device).await;
    let bytes = pdf(10);
    let token = edge.upload(CREDENTIAL, "first", &bytes).await;
    let (_, body) = edge.finalize(CREDENTIAL, &token).await;
    let ended = now() + jiff::SignedDuration::from_secs(10);
    edge.end(operation_of(&body), ended).await;
    let other = edge.upload(CREDENTIAL, "other", &pdf(20)).await;
    let (_, other) = edge.finalize(CREDENTIAL, &other).await;

    // What a finalize does: it holds the files until it commits. The key is the one of the sweep.
    let mut capture = edge.harness.pool().begin().await.expect("a transaction");
    sqlx::query("select pg_advisory_xact_lock(x'5241544146494c45'::bigint)")
        .execute(&mut *capture)
        .await
        .expect("the lock");
    let much_later = ended + jiff::SignedDuration::from_hours(3);
    let release = async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "select exists (select from pg_locks where locktype = 'advisory' and not granted
                   and database = (select oid from pg_database where datname = current_database()))",
            )
            .fetch_one(&mut *capture)
            .await
            .expect("the locks");
            if waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        sqlx::query("update operations.capture_files set sha256 = $2 where operation_id = $1")
            .bind(operation_of(&other))
            .bind(digest(&bytes))
            .execute(&mut *capture)
            .await
            .expect("another capture of the same bytes");
        capture.commit().await.expect("a commit");
    };
    let both = async { tokio::join!(edge.sweep(much_later), release) };
    tokio::time::timeout(std::time::Duration::from_secs(20), both)
        .await
        .expect("the sweep waits for the capture");
    assert!(edge.published(&digest(&bytes)).exists());
    edge.harness.cleanup().await.expect("cleanup");
}
