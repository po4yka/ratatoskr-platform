//! Uploading the Data Export of a social account (`docs/specs/social-export-acceptance.md`).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::response::IntoResponse as _;
use axum::routing::post;
use http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt as _;
use platform_core::config::{GatewayConfig, GatewayRouteConfig};
use platform_http::CheckName;
use platform_http::RuntimeState;
use platform_identity::{DeviceKind, NewSession, SessionKind};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::{ApiState, auth};
use tokio::sync::mpsc;
use uuid::Uuid;

mod common_session;

use common_session::{AUDIENCE, CREDENTIAL, app, now, seed_session, send, state};

const CHUNK: usize = 65_536;
const CEILING: u64 = 536_870_912;

struct Service {
    address: std::net::SocketAddr,
    seen: mpsc::Receiver<(HeaderMap, Vec<u8>)>,
}

/// A service that answers its receipt route with `answer`, and nothing else.
async fn service(answer: StatusCode) -> Service {
    let (sender, seen) = mpsc::channel(4);
    let handler = move |headers: HeaderMap, body: Body| {
        let sender = sender.clone();
        async move {
            let bytes = body.collect().await.expect("the whole body").to_bytes();
            sender
                .send((headers, bytes.to_vec()))
                .await
                .expect("the test listens");
            if answer.is_success() {
                return answer.into_response();
            }
            let body = serde_json::json!({
                "code": "instagram.request.invalid",
                "message": "This export cannot be read.",
                "retryable": false,
            });
            (answer, axum::Json(body)).into_response()
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().route("/v1/data-exports", post(handler));
    tokio::spawn(async move { axum::serve(listener, router).await });
    Service { address, seen }
}

struct Edge {
    harness: TestDatabase,
    app: Router,
    user: Uuid,
    health: Arc<RuntimeState>,
    _staging: tempfile::TempDir,
}

fn is_ready(health: &RuntimeState, provider: &str) {
    health.set_archive_receipt_ready(provider, true);
}

impl Edge {
    async fn new(kind: SessionKind, service: std::net::SocketAddr) -> Self {
        Self::with(kind, service, |_| ()).await
    }

    async fn with(
        kind: SessionKind,
        service: std::net::SocketAddr,
        change: impl FnOnce(&mut ApiState),
    ) -> Self {
        let harness = TestDatabase::create().await.expect("a test database");
        let staging = tempfile::tempdir().expect("a staging root");
        let user = seed_session(harness.pool(), CREDENTIAL, AUDIENCE, kind).await;
        let mut state = state(&harness);
        state.archive_staging_root = Arc::new(staging.path().to_owned());
        state.archive_free_bytes = Arc::new(|_| Ok(u64::MAX));
        state.gateway = platform_public_api::gateway::Gateway::from_config(&GatewayConfig {
            routes: ["instagram", "threads"]
                .map(|name| {
                    let route = GatewayRouteConfig {
                        prefix: format!("/v1/{name}"),
                        listener: service,
                        class: None,
                        capabilities_path: "/v1/capabilities".to_owned(),
                        archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
                    };
                    (name.to_owned(), route)
                })
                .into_iter()
                .collect::<BTreeMap<_, _>>(),
            ..GatewayConfig::default()
        });
        let health = Arc::clone(&state.health);
        health.set_archive_staging_ready(true);
        health.set_consumer_running(CheckName::ConsumerOperationReports, true);
        is_ready(&health, "instagram");
        is_ready(&health, "threads");
        change(&mut state);
        Self {
            app: app(state),
            harness,
            user,
            health,
            _staging: staging,
        }
    }

    async fn prepare(
        &self,
        provider: &str,
        key: &str,
        bytes: &[u8],
    ) -> (StatusCode, serde_json::Value) {
        let body = serde_json::json!({ "sha256": digest(bytes), "byte_size": bytes.len() });
        self.prepare_with(provider, key, &body).await
    }

    async fn prepare_with(
        &self,
        provider: &str,
        key: &str,
        body: &serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let request = Request::post(format!("/v1/social-exports/{provider}"))
            .header("authorization", format!("Bearer {CREDENTIAL}"))
            .header("idempotency-key", key)
            .body(Body::from(body.to_string()))
            .unwrap();
        send(&self.app, request).await
    }

    async fn open(&self, path: &str, bytes: &[u8]) -> (StatusCode, serde_json::Value) {
        self.open_as(CREDENTIAL, path, bytes).await
    }

    async fn open_as(
        &self,
        credential: &str,
        path: &str,
        bytes: &[u8],
    ) -> (StatusCode, serde_json::Value) {
        let body = serde_json::json!({
            "declared_size_bytes": bytes.len(),
            "media_type": "application/zip",
            "digest": { "algorithm": "sha256", "hex": digest(bytes) },
            "chunk_size_bytes": CHUNK,
        });
        call(
            &self.app,
            credential,
            "POST",
            path,
            body.to_string().into_bytes(),
        )
        .await
    }

    /// Prepare, open and send every chunk. Returns the operation and the path of the session.
    async fn upload(&self, provider: &str, key: &str, bytes: &[u8]) -> (Uuid, String) {
        let (status, prepared) = self.prepare(provider, key, bytes).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{prepared}");
        let path = prepared["upload_path"].as_str().unwrap();
        let (status, opened) = self.open(path, bytes).await;
        assert_eq!(status, StatusCode::CREATED, "{opened}");
        let session = format!("{path}/{}", opened["resumption_token"].as_str().unwrap());
        for (index, chunk) in bytes.chunks(CHUNK).enumerate() {
            let path = format!("{session}/chunks/{index}");
            let (status, receipt) = call(&self.app, CREDENTIAL, "PUT", &path, chunk.to_vec()).await;
            assert_eq!(status, StatusCode::OK, "{receipt}");
        }
        (operation_of(&prepared), session)
    }

    async fn finalize(&self, session: &str) -> (StatusCode, serde_json::Value) {
        let token = session.rsplit('/').next().unwrap();
        let body = serde_json::json!({ "resumption_token": token }).to_string();
        let path = format!("{session}/finalize");
        call(&self.app, CREDENTIAL, "POST", &path, body.into_bytes()).await
    }

    async fn cancel(&self, operation: Uuid) -> (StatusCode, serde_json::Value) {
        let path = format!("/v1/operations/{operation}/cancel");
        call(&self.app, CREDENTIAL, "POST", &path, Vec::new()).await
    }

    async fn operations(&self) -> i64 {
        sqlx::query_scalar("select count(*) from operations.operations")
            .fetch_one(self.harness.pool())
            .await
            .unwrap()
    }

    async fn error_code(&self, operation: Uuid) -> Option<String> {
        sqlx::query_scalar("select code from operations.operation_errors where operation_id = $1")
            .bind(operation)
            .fetch_optional(self.harness.pool())
            .await
            .unwrap()
    }

    async fn capabilities(&self) -> Vec<String> {
        let (status, document) =
            call(&self.app, CREDENTIAL, "GET", "/v1/capabilities", Vec::new()).await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_value(document["capabilities"].clone()).unwrap()
    }
}

fn digest(bytes: &[u8]) -> String {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .fold(String::new(), |hex, byte| format!("{hex}{byte:02x}"))
}

fn operation_of(prepared: &serde_json::Value) -> Uuid {
    prepared["operation_id"].as_str().unwrap().parse().unwrap()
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
        .unwrap();
    send(app, request).await
}

/// A second session of `user`: a device of `kind`.
async fn device_session(pool: &sqlx::PgPool, user: Uuid, kind: DeviceKind, credential: &str) {
    let secret = platform_identity::SecretDigest::of(credential);
    let device = platform_identity::device::register_device(pool, user, kind, None, secret, now())
        .await
        .expect("a device");
    platform_identity::session::create_session(
        pool,
        &NewSession {
            user_id: user,
            kind: SessionKind::Device,
            device_id: Some(device.device_id),
            audience: AUDIENCE,
            token: Some(auth::credential_digest(credential)),
            issued_at: now(),
            expires_at: now() + jiff::SignedDuration::from_hours(1),
        },
    )
    .await
    .expect("a session");
}

#[tokio::test]
async fn an_export_reaches_its_service_with_the_claims_of_edge() {
    let mut service = service(StatusCode::ACCEPTED).await;
    let edge = Edge::new(SessionKind::Browser, service.address).await;
    let export = vec![7; CHUNK + 9];
    let (operation, session) = edge.upload("instagram", "instagram-1", &export).await;

    let (status, stored) = edge.finalize(&session).await;
    assert_eq!(status, StatusCode::OK, "{stored}");
    assert_eq!(stored["blob_ref"]["owner_service"], "ratatoskr-instagram");
    let (headers, body) = service.seen.recv().await.expect("a delivery");
    assert_eq!(body, export);
    for (name, expected) in [
        ("content-type", "application/zip".to_owned()),
        ("content-length", export.len().to_string()),
        ("x-ratatoskr-user-id", edge.user.to_string()),
        ("x-ratatoskr-operation-id", operation.to_string()),
        ("x-ratatoskr-archive-sha256", digest(&export)),
        ("x-ratatoskr-archive-byte-size", export.len().to_string()),
    ] {
        assert_eq!(headers[name], expected.as_str(), "{name}");
    }
    assert!(headers.contains_key("x-correlation-id"));
    assert!(!headers.contains_key("authorization"));
    assert!(!headers.contains_key("x-ratatoskr-device-id"));

    let (kind, reporter): (String, String) =
        sqlx::query_as("select kind, reporter from operations.operations where operation_id = $1")
            .bind(operation)
            .fetch_one(edge.harness.pool())
            .await
            .unwrap();
    assert_eq!(kind, "social_export.import");
    assert_eq!(reporter, "ratatoskr-instagram");
    // A repeat of the finalize gets the result and sends nothing again.
    assert_eq!(edge.finalize(&session).await.0, StatusCode::OK);
    assert!(service.seen.try_recv().is_err());
}

#[tokio::test]
async fn the_same_file_chosen_again_goes_on_where_it_stopped() {
    let service = service(StatusCode::ACCEPTED).await;
    let edge = Edge::new(SessionKind::Browser, service.address).await;
    let export = vec![7; CHUNK + 9];
    let (_, session) = edge.upload("threads", "threads-1", &export).await;

    let (status, prepared) = edge.prepare("threads", "threads-1", &export).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let path = prepared["upload_path"].as_str().unwrap();
    // The user may go on with another device.
    device_session(edge.harness.pool(), edge.user, DeviceKind::Mobile, "phone").await;
    let (status, opened) = edge.open_as("phone", path, &export).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(session.ends_with(opened["resumption_token"].as_str().unwrap()));
    let (status, arrived) = call(
        &edge.app,
        "phone",
        "GET",
        &format!("{session}/status"),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        arrived["received_chunks"],
        serde_json::json!([0, 1]),
        "{arrived}"
    );
    assert_eq!(edge.operations().await, 1);
}

#[tokio::test]
async fn an_export_agent_and_the_bot_get_no_upload() {
    let service = service(StatusCode::ACCEPTED).await;
    // The device that `seed_session` registers is an export agent.
    for kind in [SessionKind::Device, SessionKind::TelegramMiniApp] {
        let edge = Edge::new(kind, service.address).await;
        let (status, _) = edge.prepare("instagram", "key", b"zip").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{kind:?}");
        assert_eq!(edge.operations().await, 0);
    }
}

#[tokio::test]
async fn another_user_and_another_provider_find_nothing() {
    let service = service(StatusCode::ACCEPTED).await;
    let edge = Edge::new(SessionKind::Browser, service.address).await;
    let export = vec![7; 9];
    let (_, session) = edge.upload("instagram", "key", &export).await;
    let path = session.rsplit_once('/').unwrap().0.to_owned();
    seed_session(
        edge.harness.pool(),
        "foreign",
        AUDIENCE,
        SessionKind::Browser,
    )
    .await;
    let status = format!("{session}/status");

    assert_eq!(
        edge.open_as("foreign", &path, &export).await.0,
        StatusCode::NOT_FOUND
    );
    let foreign = call(&edge.app, "foreign", "GET", &status, Vec::new()).await;
    assert_eq!(foreign.0, StatusCode::NOT_FOUND);
    let other = path.replace("instagram", "threads");
    assert_eq!(edge.open(&other, &export).await.0, StatusCode::NOT_FOUND);
    let archive = path.replace("social-exports/instagram", "ai-archives/chatgpt");
    assert_eq!(edge.open(&archive, &export).await.0, StatusCode::NOT_FOUND);
    for provider in ["x", "chatgpt"] {
        let (status, _) = edge.prepare(provider, "key", &export).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{provider}");
    }
}

#[tokio::test]
async fn the_ceiling_has_a_code_of_its_own() {
    let service = service(StatusCode::ACCEPTED).await;
    let edge = Edge::new(SessionKind::Browser, service.address).await;
    let largest = serde_json::json!({ "sha256": digest(b""), "byte_size": CEILING });
    let above = serde_json::json!({ "sha256": digest(b""), "byte_size": CEILING + 1 });

    let (status, _) = edge.prepare_with("instagram", "largest", &largest).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let (status, fault) = edge.prepare_with("instagram", "above", &above).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(fault["code"], "platform.social_export.too_large");
    assert_eq!(fault["retryable"], false);
}

#[tokio::test]
async fn a_deployment_with_a_lower_limit_keeps_it() {
    let service = service(StatusCode::ACCEPTED).await;
    let edge = Edge::with(SessionKind::Browser, service.address, |state| {
        state.archive_max_bytes = 1_048_576;
    })
    .await;
    let above = serde_json::json!({ "sha256": digest(b""), "byte_size": 1_048_577 });
    let (_, fault) = edge.prepare_with("instagram", "above", &above).await;
    assert_eq!(fault["code"], "platform.social_export.too_large");
}

#[tokio::test]
async fn a_host_without_room_says_so_and_creates_nothing() {
    let service = service(StatusCode::ACCEPTED).await;
    let edge = Edge::with(SessionKind::Browser, service.address, |state| {
        state.archive_free_bytes = Arc::new(|_| Ok(0));
    })
    .await;
    let (status, fault) = edge.prepare("instagram", "key", b"zip").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(fault["code"], "platform.social_export.storage_full");
    assert_eq!(edge.operations().await, 0);
}

#[tokio::test]
async fn a_capability_names_each_provider_that_can_take_an_export() {
    let service = service(StatusCode::ACCEPTED).await;
    let edge = Edge::new(SessionKind::Browser, service.address).await;
    let named = edge.capabilities().await;
    assert!(
        named.contains(&"social_exports.instagram".to_owned()),
        "{named:?}"
    );
    assert!(named.contains(&"social_exports.threads".to_owned()));

    edge.health.set_archive_receipt_ready("threads", false);
    let named = edge.capabilities().await;
    assert!(named.contains(&"social_exports.instagram".to_owned()));
    assert!(!named.contains(&"social_exports.threads".to_owned()));
    let (status, fault) = edge.prepare("threads", "key", b"zip").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(fault["retryable"], true);
    assert_eq!(
        edge.prepare("instagram", "key", b"zip").await.0,
        StatusCode::ACCEPTED
    );

    // Without the reports no import would ever end.
    edge.health
        .set_consumer_running(CheckName::ConsumerOperationReports, false);
    let named = edge.capabilities().await;
    assert!(!named.contains(&"social_exports.instagram".to_owned()));
}

#[tokio::test]
async fn an_import_is_cancelled_until_its_delivery() {
    let service = service(StatusCode::ACCEPTED).await;
    let edge = Edge::new(SessionKind::Browser, service.address).await;
    let export = vec![7; 9];
    let (operation, session) = edge.upload("instagram", "first", &export).await;
    let (status, ended) = edge.cancel(operation).await;
    assert_eq!(status, StatusCode::OK, "{ended}");
    assert_eq!(ended["status"], "cancelled");
    let (status, fault) = edge.finalize(&session).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(fault["code"], "platform.social_export.cancelled");
    let path = session.rsplit_once('/').unwrap().0;
    let (_, fault) = edge.open(path, &export).await;
    assert_eq!(fault["code"], "platform.social_export.cancelled");

    let (operation, session) = edge.upload("instagram", "second", &export).await;
    assert_eq!(edge.finalize(&session).await.0, StatusCode::OK);
    assert_eq!(edge.cancel(operation).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn an_export_that_the_service_refuses_ends_its_operation() {
    let service = service(StatusCode::BAD_REQUEST).await;
    let edge = Edge::new(SessionKind::Browser, service.address).await;
    let export = vec![7; 9];
    let (operation, session) = edge.upload("instagram", "key", &export).await;
    let (status, fault) = edge.finalize(&session).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(fault["code"], "instagram.request.invalid");
    assert_eq!(
        edge.error_code(operation).await.as_deref(),
        Some("platform.social_export.delivery_failed")
    );
    let path = session.rsplit_once('/').unwrap().0;
    let (status, fault) = edge.open(path, &export).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(fault["code"], "platform.social_export.ended");
}

#[tokio::test]
async fn a_service_that_fails_keeps_the_upload() {
    let service = service(StatusCode::SERVICE_UNAVAILABLE).await;
    let edge = Edge::new(SessionKind::Browser, service.address).await;
    let (operation, session) = edge.upload("threads", "key", &[7; 9]).await;
    let (status, _) = edge.finalize(&session).await;
    assert!(status.is_server_error(), "{status}");
    assert_eq!(edge.error_code(operation).await, None);
    let (status, _) = call(
        &edge.app,
        CREDENTIAL,
        "GET",
        &format!("{session}/status"),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}
