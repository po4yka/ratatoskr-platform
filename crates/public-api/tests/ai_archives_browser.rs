//! A person who uploads the export of an AI provider in the browser
//! (`docs/specs/ai-archive-acceptance.md`). Every request of the browser carries the real cookie.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode, header};
use platform_http::ActorLimiter;
use platform_identity::{DeviceKind, NewSession, SecretDigest, SessionKind};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::{ApiState, auth};
use tokio::sync::mpsc;
use tower::ServiceExt as _;
use uuid::Uuid;

mod support;

use support::{
    AUDIENCE, DEVICE_SECRET, app, device_credential, now, open_session, prepare_and_open,
    receipt_stub, send, sha256_hex, state,
};

const ORIGIN: &str = "https://app.example.test";
const COOKIE: &str = "a-browser-cookie";
const CHUNK: usize = 65_536;

struct Edge {
    harness: TestDatabase,
    state: ApiState,
    app: Router,
    user: Uuid,
    _staging: tempfile::TempDir,
}

impl Edge {
    async fn new() -> Self {
        Self::at("127.0.0.1:9".parse().unwrap()).await
    }

    /// An Edge whose importer of `chatgpt` listens at `importer`, and a user with a browser session.
    async fn at(importer: std::net::SocketAddr) -> Self {
        let harness = TestDatabase::create().await.expect("a test database");
        let staging = tempfile::tempdir().expect("a staging root");
        let mut state = state(&harness, importer);
        state.archive_staging_root = Arc::new(staging.path().to_owned());
        state.archive_free_bytes = Arc::new(|_| Ok(u64::MAX));
        state.web_origin = Some(ORIGIN.to_owned());
        let user = platform_identity::user::create_user(harness.pool(), now())
            .await
            .expect("a user")
            .user_id;
        let edge = Self {
            app: app(state.clone()),
            harness,
            state,
            user,
            _staging: staging,
        };
        edge.browser(user, COOKIE).await;
        edge
    }

    async fn browser(&self, user: Uuid, cookie: &str) {
        let audience = platform_identity::browser::browser_audience(AUDIENCE);
        self.session(user, SessionKind::Browser, None, &audience, cookie)
            .await;
    }

    async fn session(
        &self,
        user_id: Uuid,
        kind: SessionKind,
        device_id: Option<Uuid>,
        audience: &str,
        credential: &str,
    ) {
        let session = NewSession {
            user_id,
            kind,
            device_id,
            audience,
            token: Some(auth::credential_digest(credential)),
            issued_at: now(),
            expires_at: now() + jiff::SignedDuration::from_hours(1),
        };
        platform_identity::session::create_session(self.harness.pool(), &session)
            .await
            .expect("a session");
    }

    async fn device(&self, kind: DeviceKind) -> Uuid {
        let secret = SecretDigest::of(DEVICE_SECRET);
        platform_identity::device::register_device(
            self.harness.pool(),
            self.user,
            kind,
            None,
            secret,
            now(),
        )
        .await
        .expect("a device")
        .device_id
    }

    async fn prepare(&self, key: &str, bytes: &[u8]) -> (StatusCode, serde_json::Value) {
        self.prepare_at("chatgpt", key, bytes).await
    }

    async fn prepare_at(
        &self,
        provider: &str,
        key: &str,
        bytes: &[u8],
    ) -> (StatusCode, serde_json::Value) {
        let mut request = browser_request(
            COOKIE,
            "POST",
            &format!("/v1/ai-archives/{provider}"),
            declaration(bytes),
        );
        request
            .headers_mut()
            .insert("idempotency-key", key.parse().unwrap());
        send(&self.app, request).await
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        body: impl Into<Body>,
    ) -> (StatusCode, serde_json::Value) {
        send(&self.app, browser_request(COOKIE, method, path, body)).await
    }

    /// Prepare and open. Returns the path of the uploads and the token.
    async fn open(&self, key: &str, bytes: &[u8]) -> (String, String) {
        let (status, prepared) = self.prepare(key, bytes).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{prepared}");
        let path = prepared["upload_path"].as_str().unwrap().to_owned();
        let (status, opened) = self.call("POST", &path, opening(bytes)).await;
        assert_eq!(status, StatusCode::CREATED, "{opened}");
        (
            path,
            opened["resumption_token"].as_str().unwrap().to_owned(),
        )
    }

    async fn capabilities(&self, request: Request<Body>) -> Vec<String> {
        let (status, document) = send(&self.app, request).await;
        assert_eq!(status, StatusCode::OK, "{document}");
        let names: Vec<String> = serde_json::from_value(document["capabilities"].clone()).unwrap();
        names
            .into_iter()
            .filter(|name| name.starts_with("ai_archives."))
            .collect()
    }

    async fn imports(&self) -> i64 {
        sqlx::query_scalar("select count(*) from operations.archive_acceptances")
            .fetch_one(self.harness.pool())
            .await
            .unwrap()
    }
}

fn declaration(bytes: &[u8]) -> String {
    serde_json::json!({ "sha256": sha256_hex(bytes), "byte_size": bytes.len() }).to_string()
}

fn opening(bytes: &[u8]) -> String {
    serde_json::json!({
        "declared_size_bytes": bytes.len(),
        "media_type": "application/zip",
        "digest": { "algorithm": "sha256", "hex": sha256_hex(bytes) },
        "chunk_size_bytes": CHUNK,
    })
    .to_string()
}

fn browser_request(cookie: &str, method: &str, path: &str, body: impl Into<Body>) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, format!("__Host-ratatoskr-session={cookie}"))
        .header(header::ORIGIN, ORIGIN)
        .header("x-ratatoskr-web-request", "1")
        .body(body.into())
        .unwrap()
}

fn bearer_request(credential: &str, method: &str, path: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {credential}"))
        .header("idempotency-key", "a-key")
        .body(Body::from(declaration(b"zip")))
        .unwrap()
}

#[tokio::test]
async fn a_browser_uploads_an_archive_that_belongs_to_the_user_and_to_no_device() {
    let (sender, mut seen) = mpsc::channel(4);
    let (importer, stub) = receipt_stub(sender).await;
    let edge = Edge::at(importer).await;
    let archive = vec![7; CHUNK + 9];
    let (path, token) = edge.open("chatgpt:1", &archive).await;
    for (index, chunk) in archive.chunks(CHUNK).enumerate() {
        let at = format!("{path}/{token}/chunks/{index}");
        let (status, receipt) = edge.call("PUT", &at, chunk.to_vec()).await;
        assert_eq!(status, StatusCode::OK, "{receipt}");
    }
    let body = serde_json::json!({ "resumption_token": token }).to_string();
    let (status, stored) = edge
        .call("POST", &format!("{path}/{token}/finalize"), body)
        .await;
    assert_eq!(status, StatusCode::OK, "{stored}");
    assert_eq!(stored["outcome"], "stored");

    let (_, headers, delivered) = seen.recv().await.expect("a delivery");
    assert_eq!(delivered, archive);
    assert_eq!(
        headers["x-ratatoskr-user-id"],
        edge.user.to_string().as_str()
    );
    assert_eq!(headers["x-ratatoskr-session-kind"], "browser");
    for absent in ["x-ratatoskr-device-id", "cookie", "authorization"] {
        assert!(!headers.contains_key(absent), "{absent}");
    }
    let (kind, device): (String, Option<Uuid>) = sqlx::query_as(
        "select o.kind, a.device_id from operations.operations o
           join operations.archive_acceptances a using (operation_id)",
    )
    .fetch_one(edge.harness.pool())
    .await
    .unwrap();
    assert_eq!(kind, "ai_archive.import");
    assert_eq!(device, None);
    stub.abort();
}

#[tokio::test]
async fn a_page_that_was_closed_goes_on_with_the_same_file() {
    let edge = Edge::new().await;
    let archive = vec![7; CHUNK + 9];
    let (path, token) = edge.open("chatgpt:1", &archive).await;
    let at = format!("{path}/{token}/chunks/0");
    assert_eq!(
        edge.call("PUT", &at, archive[..CHUNK].to_vec()).await.0,
        StatusCode::OK
    );

    assert_eq!(
        edge.open("chatgpt:1", &archive).await,
        (path.clone(), token.clone())
    );
    let (status, arrived) = edge
        .call("GET", &format!("{path}/{token}/status"), Body::empty())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(arrived["received_chunks"], serde_json::json!([0]));
    assert_eq!(edge.imports().await, 1);
}

#[tokio::test]
async fn the_browser_and_the_export_agent_do_not_see_the_transfer_of_the_other() {
    let edge = Edge::new().await;
    let agent = edge.device(DeviceKind::ExportAgent).await;
    let agent = device_credential(&edge.app, agent).await;
    let archive = vec![7; 9];
    let digest = sha256_hex(&archive);
    let (browser_path, browser_token) = edge.open("chatgpt:1", &archive).await;
    let chunk = u32::try_from(CHUNK).unwrap();
    let (_, agent_path, agent_token) =
        prepare_and_open(&edge.app, &agent, "agent-1", &digest, 9, chunk).await;

    let status = format!("{browser_path}/{browser_token}/status");
    let (answer, _) = send(&edge.app, bearer_request(&agent, "GET", &status)).await;
    assert_eq!(answer, StatusCode::NOT_FOUND);
    let opened = open_session(
        &edge.app,
        &agent,
        &browser_path,
        &digest,
        9,
        chunk,
        "application/zip",
    )
    .await;
    assert_eq!(opened.0, StatusCode::NOT_FOUND);

    let status = format!("{agent_path}/{agent_token}/status");
    let (answer, _) = edge.call("GET", &status, Body::empty()).await;
    assert_eq!(answer, StatusCode::NOT_FOUND);
    let (answer, _) = edge.call("POST", &agent_path, opening(&archive)).await;
    assert_eq!(answer, StatusCode::NOT_FOUND);

    // The key of the agent names its import, so the browser needs a key of its own.
    let (answer, fault) = edge.prepare("agent-1", &archive).await;
    assert_eq!(answer, StatusCode::CONFLICT, "{fault}");
    assert_eq!(fault["code"], "platform.request.idempotency_conflict");
}

#[tokio::test]
async fn another_user_finds_nothing() {
    let edge = Edge::new().await;
    let (path, token) = edge.open("chatgpt:1", b"zip").await;
    let other = platform_identity::user::create_user(edge.harness.pool(), now())
        .await
        .expect("a user")
        .user_id;
    edge.browser(other, "a-foreign-cookie").await;
    for (method, at, body) in [
        ("POST", path.clone(), opening(b"zip")),
        ("GET", format!("{path}/{token}/status"), String::new()),
        ("PUT", format!("{path}/{token}/chunks/0"), "zip".to_owned()),
    ] {
        let request = browser_request("a-foreign-cookie", method, &at, body);
        assert_eq!(
            send(&edge.app, request).await.0,
            StatusCode::NOT_FOUND,
            "{method} {at}"
        );
    }
}

#[tokio::test]
async fn every_other_session_gets_the_same_refusal_and_no_capability() {
    let edge = Edge::new().await;
    let mut callers = Vec::new();
    for (kind, credential) in [
        (DeviceKind::Mobile, "a-phone"),
        (DeviceKind::BrowserExtension, "an-extension"),
        (DeviceKind::ObsidianPlugin, "a-plugin"),
    ] {
        let device = edge.device(kind).await;
        edge.session(
            edge.user,
            SessionKind::Device,
            Some(device),
            AUDIENCE,
            credential,
        )
        .await;
        callers.push(credential);
    }
    for (kind, credential) in [
        (SessionKind::TelegramMiniApp, "a-mini-app"),
        (SessionKind::ApiToken, "an-api-token"),
        (SessionKind::Service, "a-service"),
    ] {
        edge.session(edge.user, kind, None, AUDIENCE, credential)
            .await;
        callers.push(credential);
    }
    for credential in callers {
        let request = bearer_request(credential, "POST", "/v1/ai-archives/chatgpt");
        let (status, fault) = send(&edge.app, request).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{credential}");
        assert_eq!(fault["code"], "platform.resource.not_found", "{credential}");
        let request = bearer_request(credential, "GET", "/v1/capabilities");
        assert!(edge.capabilities(request).await.is_empty(), "{credential}");
    }
    assert_eq!(edge.imports().await, 0);
}

#[tokio::test]
async fn a_forged_request_with_the_cookie_changes_nothing() {
    let edge = Edge::new().await;
    for missing in ["origin", "x-ratatoskr-web-request"] {
        let mut request = browser_request(
            COOKIE,
            "POST",
            "/v1/ai-archives/chatgpt",
            declaration(b"zip"),
        );
        request
            .headers_mut()
            .insert("idempotency-key", "forged".parse().unwrap());
        request.headers_mut().remove(missing);
        assert_eq!(
            send(&edge.app, request).await.0,
            StatusCode::FORBIDDEN,
            "{missing}"
        );
    }
    assert_eq!(edge.imports().await, 0);
}

#[tokio::test]
async fn a_capability_names_each_provider_whose_whole_path_is_ready() {
    let edge = Edge::new().await;
    let ask = || browser_request(COOKIE, "GET", "/v1/capabilities", Body::empty());
    // `claude` has no route in this deployment.
    assert_eq!(edge.capabilities(ask()).await, ["ai_archives.chatgpt"]);
    let (status, _) = edge.prepare_at("claude", "claude:1", b"zip").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let agent = edge.device(DeviceKind::ExportAgent).await;
    let agent = device_credential(&edge.app, agent).await;
    let request = bearer_request(&agent, "GET", "/v1/capabilities");
    assert_eq!(edge.capabilities(request).await, ["ai_archives.chatgpt"]);

    let health = &edge.state.health;
    let breaks: [&dyn Fn(bool); 3] = [
        &|ready| health.set_archive_staging_ready(ready),
        &|ready| health.set_archive_receipt_ready("chatgpt", ready),
        &|ready| health.set_archive_report_ready("chatgpt", ready),
    ];
    for part in breaks {
        part(false);
        assert_eq!(edge.capabilities(ask()).await, Vec::<String>::new());
        let (status, _) = edge.prepare("chatgpt:1", b"zip").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        part(true);
        assert_eq!(edge.capabilities(ask()).await, ["ai_archives.chatgpt"]);
    }
}

/// An archive of 10 GiB has more chunks than the allowance of a minute, so the upload meets the
/// limit. It has to be a pause and not an end.
#[tokio::test]
async fn a_chunk_above_the_allowance_waits_and_the_upload_goes_on() {
    let mut edge = Edge::new().await;
    let archive = vec![7; CHUNK + 9];
    // The preparation, the open and one chunk.
    edge.state.actor_limit = Arc::new(ActorLimiter::new(3));
    edge.app = app(edge.state.clone());
    let (path, token) = edge.open("chatgpt:1", &archive).await;
    let at = |index: usize| format!("{path}/{token}/chunks/{index}");
    let (status, _) = edge.call("PUT", &at(0), archive[..CHUNK].to_vec()).await;
    assert_eq!(status, StatusCode::OK);

    let request = browser_request(COOKIE, "PUT", &at(1), archive[CHUNK..].to_vec());
    let refused = edge.app.clone().oneshot(request).await.unwrap();
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    let wait: u64 = refused.headers()[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=20).contains(&wait), "{wait}");

    // The allowance came back.
    edge.state.actor_limit = Arc::new(ActorLimiter::new(120));
    edge.app = app(edge.state.clone());
    let (status, receipt) = edge.call("PUT", &at(1), archive[CHUNK..].to_vec()).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(receipt["received_chunks_count"], 2);
}
