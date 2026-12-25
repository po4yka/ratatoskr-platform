//! The channel-digest read routes (XR-021 CONTRACTS.md S08): Platform authenticates the caller,
//! then asks the digest service on its loopback port with the service bearer and the owner header,
//! and relays the typed answer.
//!
//! The digest service is a stub that checks the credentials it is given, so a request that carried
//! the caller's own session token, or no owner, or the wrong owner, is a failed test and not a pass.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::response::IntoResponse as _;
use axum::routing::get;
use axum::{Json, Router};
use http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt as _;
use platform_core::RuntimeRole;
use platform_core::config::PublicConfig;
use platform_http::{HttpState, RuntimeState};
use platform_identity::{NewSession, SessionKind};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::channel_digests::ChannelDigestsClient;
use platform_public_api::{ApiState, auth};
use secrecy::SecretString;
use tower::ServiceExt as _;
use uuid::Uuid;

const CREDENTIAL: &str = "channel-digest-reads-credential-0000";
const AUDIENCE: &str = "edge";
const SERVICE_SECRET: &str = "digest-service-secret-0123456789";

/// A result id the stub answers 404 for.
const MISSING: &str = "00000000-0000-4000-8000-000000000404";
/// A result id the stub answers 500 for.
const BROKEN: &str = "00000000-0000-4000-8000-000000000500";
/// A result id the stub answers with a body that is not JSON.
const NOT_JSON: &str = "00000000-0000-4000-8000-0000000000aa";
/// A result id the stub answers with a body above the 262144-byte cap.
const OVERSIZED: &str = "00000000-0000-4000-8000-0000000000bb";
/// A result id the stub answers with JSON that is not a result view.
const WRONG_SHAPE: &str = "00000000-0000-4000-8000-0000000000cc";
/// A result id the stub answers with a recap that has no topic, which the contract refuses.
const WRONG_RECAP: &str = "00000000-0000-4000-8000-0000000000dd";
/// A cursor that the digest service does not know.
const STALE_CURSOR: &str = "c3RhbGU";
/// The cursor that the stub hands out.
const NEXT_CURSOR: &str = "MjAyNi0xMC0xMFQwNjowMDowMFo";
/// A result the stub knows.
const KNOWN: &str = "018f0000-0000-7000-8000-000000000003";

fn now() -> jiff::Timestamp {
    jiff::Timestamp::now() // wall-clock: the handlers under test read the clock themselves
}

/// One request the digest stub accepted: its path and its query parameters.
type Recorded = (String, BTreeMap<String, String>);

#[derive(Debug, Clone, Default)]
struct Seen {
    requests: Arc<Mutex<Vec<Recorded>>>,
}

#[derive(Clone)]
struct Stub {
    seen: Seen,
    owner: Uuid,
}

impl Stub {
    /// Refuse anything that is not the service bearer plus the expected owner header.
    fn authorized(&self, headers: &HeaderMap) -> bool {
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            == Some(&format!("Bearer {SERVICE_SECRET}"))
            && headers
                .get("x-ratatoskr-owner-id")
                .and_then(|value| value.to_str().ok())
                == Some(&self.owner.to_string())
    }

    fn record(&self, path: &str, query: BTreeMap<String, String>) {
        self.seen
            .requests
            .lock()
            .expect("an uncontended recorder")
            .push((path.to_owned(), query));
    }
}

async fn subscriptions(
    State(stub): State<Stub>,
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
) -> axum::response::Response {
    if !stub.authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let stale = query
        .get("cursor")
        .is_some_and(|cursor| cursor == STALE_CURSOR);
    stub.record("/v1/subscriptions", query);
    if stale {
        return StatusCode::BAD_REQUEST.into_response();
    }
    Json(serde_json::json!({
        "subscriptions": [{
            "subscription_id": "018f0000-0000-7000-8000-000000000001",
            "channel_username": "example_channel",
            "enabled": true,
            "read_state": "not_found",
            "read_state_at": "2026-10-10T05:00:00Z"
        }],
        "next_cursor": NEXT_CURSOR
    }))
    .into_response()
}

async fn results(
    State(stub): State<Stub>,
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
) -> axum::response::Response {
    if !stub.authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    stub.record("/v1/results", query);
    Json(serde_json::json!({
        "results": [{
            "result_id": KNOWN,
            "run_id": "018f0000-0000-7000-8000-000000000002",
            "outcome": "failed",
            "safe_failure_class": "provider_unavailable",
            "window": window(),
            "output_language": "en",
            "trigger": "scheduled",
            "created_at": "2026-10-10T06:00:00Z"
        }],
        "next_cursor": NEXT_CURSOR
    }))
    .into_response()
}

fn window() -> serde_json::Value {
    serde_json::json!({
        "start_at": "2026-10-09T06:00:00Z",
        "end_at": "2026-10-10T06:00:00Z"
    })
}

/// A completed result. The recap cites two revisions, and the service still knows one of them.
fn completed(id: &str) -> serde_json::Value {
    let known = "channel-post-revision:018f0000-0000-7000-8000-000000000b01";
    let gone = "channel-post-revision:018f0000-0000-7000-8000-000000000b02";
    serde_json::json!({
        "result_id": id,
        "run_id": "018f0000-0000-7000-8000-000000000002",
        "outcome": "completed",
        "window": window(),
        "output_language": "en",
        "trigger": "on_demand",
        "created_at": "2026-10-10T06:00:00Z",
        "recap_id": "018f0000-0000-7000-8000-000000000004",
        "citation_count": 3,
        "result_digest": { "algorithm": "sha256", "hex": "ab".repeat(32) },
        "recap": {
            "output_language": "en",
            "headline": "A headline",
            "overview": "An overview",
            "topics": [{ "label": "One", "summary": "A topic", "citations": [known, gone] }],
            "notable_items": [],
            "coverage": { "selected_count": 3, "included_count": 3, "omitted_count": 0, "channel_count": 1 },
            "warnings": ["limited_evidence"]
        },
        "sources": [{
            "citation": known,
            "channel_username": "example_channel",
            "published_at": "2026-10-10T01:00:00Z",
            "public_link": "https://t.me/example_channel/1234"
        }]
    })
}

async fn result(
    State(stub): State<Stub>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> axum::response::Response {
    if !stub.authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    stub.record(&format!("/v1/results/{id}"), BTreeMap::new());
    match id.as_str() {
        MISSING => StatusCode::NOT_FOUND.into_response(),
        BROKEN => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        NOT_JSON => "this is not json".into_response(),
        OVERSIZED => "a".repeat(262_145).into_response(),
        WRONG_SHAPE => Json(serde_json::json!({ "unexpected": true })).into_response(),
        WRONG_RECAP => {
            let mut result = completed(&id);
            result
                .pointer_mut("/recap/topics")
                .and_then(serde_json::Value::as_array_mut)
                .expect("the topics")
                .clear();
            Json(result).into_response()
        }
        _ => Json(completed(&id)).into_response(),
    }
}

async fn start_stub(owner: Uuid) -> (std::net::SocketAddr, Seen, tokio::task::JoinHandle<()>) {
    let seen = Seen::default();
    let router = Router::new()
        .route("/v1/subscriptions", get(subscriptions))
        .route("/v1/results", get(results))
        .route("/v1/results/{result_id}", get(result))
        .with_state(Stub {
            seen: seen.clone(),
            owner,
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let address = listener.local_addr().expect("a listener address");
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .await
            .expect("the digest stub serves");
    });
    (address, seen, task)
}

fn app(state: ApiState) -> Router {
    let config = PublicConfig {
        bind: "127.0.0.1:0".parse().expect("a socket address"),
        request_timeout_seconds: 15,
        max_body_bytes: 1_048_576,
        max_concurrent_requests: 64,
        actor_requests_per_minute: 120,
    };
    platform_http::observe::public_router(
        Arc::new(HttpState::new(RuntimeRole::Edge)),
        &config,
        platform_public_api::routes(Arc::new(state)),
    )
}

async fn seed(pool: &sqlx::PgPool) -> Uuid {
    let user = platform_identity::user::create_user(pool, now())
        .await
        .expect("a user");
    platform_identity::session::create_session(
        pool,
        &NewSession {
            user_id: user.user_id,
            kind: SessionKind::Browser,
            device_id: None,
            audience: AUDIENCE,
            token: Some(auth::credential_digest(CREDENTIAL)),
            issued_at: now(),
            expires_at: now() + jiff::SignedDuration::from_hours(1),
        },
    )
    .await
    .expect("a session");
    user.user_id
}

fn state_with(harness: &TestDatabase, address: Option<std::net::SocketAddr>) -> ApiState {
    let health = Arc::new(RuntimeState::new(RuntimeRole::Edge));
    health.set_database_reachable(true);
    let mut state = ApiState::new(harness.database.clone(), AUDIENCE, health, true);
    state.channel_digests = address.map(|address| {
        Arc::new(ChannelDigestsClient::new(
            address,
            SecretString::from(SERVICE_SECRET),
        ))
    });
    state
}

async fn get_path(app: &Router, path: &str) -> (StatusCode, HeaderMap, serde_json::Value) {
    let request = Request::builder()
        .method("GET")
        .uri(path)
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .body(Body::empty())
        .expect("a request");
    let response = app.clone().oneshot(request).await.expect("a response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, headers, json)
}

#[tokio::test]
async fn results_get_forwards_bearer_and_owner_id_and_returns_the_contract_view() {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = seed(harness.pool()).await;
    let (address, seen, task) = start_stub(user).await;
    let app = app(state_with(&harness, Some(address)));

    let (status, headers, view) =
        get_path(&app, &format!("/v1/channel-digests/results/{KNOWN}")).await;

    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(view["result_id"], KNOWN);
    assert_eq!(view["outcome"], "completed");
    assert_eq!(view["citation_count"], 3);
    assert_eq!(view, completed(KNOWN), "the whole view arrives");
    assert!(
        view.get("safe_failure_class").is_none(),
        "absent optionals are not serialized: {view}"
    );
    assert_eq!(
        seen.requests.lock().expect("a recorder").len(),
        1,
        "the stub saw one authorized request"
    );
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn upstream_404_is_404() {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = seed(harness.pool()).await;
    let (address, _, task) = start_stub(user).await;
    let app = app(state_with(&harness, Some(address)));

    let (status, _, body) = get_path(&app, &format!("/v1/channel-digests/results/{MISSING}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "platform.resource.not_found");
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// CONTRACTS.md S08: only a 404 keeps its meaning; any other non-2xx answer is an invalid upstream
/// response (502), and `UpstreamUnavailable` is for a transport failure.
#[tokio::test]
async fn upstream_500_is_upstream_invalid_response() {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = seed(harness.pool()).await;
    let (address, _, task) = start_stub(user).await;
    let app = app(state_with(&harness, Some(address)));

    let (status, _, body) = get_path(&app, &format!("/v1/channel-digests/results/{BROKEN}")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["code"], "edge.upstream_invalid_response");
    task.abort();

    // A listener nobody serves is the transport failure.
    let app = app_for_dead_listener(&harness).await;
    let (status, _, body) = get_path(&app, &format!("/v1/channel-digests/results/{KNOWN}")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "edge.upstream_unavailable");
    harness.cleanup().await.expect("cleanup");
}

async fn app_for_dead_listener(harness: &TestDatabase) -> Router {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let address = listener.local_addr().expect("a listener address");
    drop(listener);
    app(state_with(harness, Some(address)))
}

#[tokio::test]
async fn oversized_or_invalid_json_is_upstream_invalid_response() {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = seed(harness.pool()).await;
    let (address, _, task) = start_stub(user).await;
    let app = app(state_with(&harness, Some(address)));

    for id in [NOT_JSON, OVERSIZED, WRONG_SHAPE, WRONG_RECAP] {
        let (status, _, body) = get_path(&app, &format!("/v1/channel-digests/results/{id}")).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{id}: {body}");
        assert_eq!(body["code"], "edge.upstream_invalid_response", "{id}");
    }
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn absent_config_is_upstream_unavailable_and_commands_still_work() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let app = app(state_with(&harness, None));

    for path in [
        "/v1/channel-digests/subscriptions".to_owned(),
        "/v1/channel-digests/results".to_owned(),
        format!("/v1/channel-digests/results/{KNOWN}"),
    ] {
        let (status, _, body) = get_path(&app, &path).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
        assert_eq!(body["code"], "edge.upstream_unavailable");
    }

    let command = Request::builder()
        .method("POST")
        .uri("/v1/channel-digests/runs")
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .header("idempotency-key", "run-without-reads")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"output_language":"en"}"#))
        .expect("a request");
    let response = app.clone().oneshot(command).await.expect("a response");
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn list_routes_pass_page_size_through() {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = seed(harness.pool()).await;
    let (address, seen, task) = start_stub(user).await;
    let app = app(state_with(&harness, Some(address)));

    let (status, _, page) = get_path(&app, "/v1/channel-digests/subscriptions?page_size=7").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page["subscriptions"][0]["channel_username"],
        "example_channel"
    );
    assert_eq!(page["subscriptions"][0]["enabled"], true);
    let (status, _, page) = get_path(&app, "/v1/channel-digests/results?page_size=100").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["results"][0]["outcome"], "failed");
    assert_eq!(
        page["results"][0]["safe_failure_class"],
        "provider_unavailable"
    );

    for path in [
        "/v1/channel-digests/subscriptions?page_size=0",
        "/v1/channel-digests/results?page_size=101",
        "/v1/channel-digests/results?page_size=many",
        "/v1/channel-digests/results?limit=5",
    ] {
        let (status, _, body) = get_path(&app, path).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
    }

    let recorded = seen.requests.lock().expect("a recorder").clone();
    assert_eq!(
        recorded,
        vec![
            (
                "/v1/subscriptions".to_owned(),
                BTreeMap::from([("page_size".to_owned(), "7".to_owned())])
            ),
            (
                "/v1/results".to_owned(),
                BTreeMap::from([("page_size".to_owned(), "100".to_owned())])
            ),
        ],
        "only the two valid requests reached the digest service"
    );
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn both_lists_pass_the_cursor_on_and_return_the_next_one() {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = seed(harness.pool()).await;
    let (address, seen, task) = start_stub(user).await;
    let app = app(state_with(&harness, Some(address)));

    let (status, _, page) = get_path(&app, "/v1/channel-digests/subscriptions").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["next_cursor"], NEXT_CURSOR);
    assert_eq!(page["subscriptions"][0]["read_state"], "not_found");
    assert_eq!(
        page["subscriptions"][0]["read_state_at"],
        "2026-10-10T05:00:00Z"
    );
    for path in [
        format!("/v1/channel-digests/subscriptions?cursor={NEXT_CURSOR}"),
        format!("/v1/channel-digests/results?page_size=5&cursor={NEXT_CURSOR}"),
    ] {
        let (status, _, page) = get_path(&app, &path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {page}");
        assert_eq!(page["next_cursor"], NEXT_CURSOR, "{path}");
    }
    let cursor = ("cursor".to_owned(), NEXT_CURSOR.to_owned());
    let size = ("page_size".to_owned(), "5".to_owned());
    assert_eq!(
        *seen.requests.lock().expect("a recorder"),
        [
            ("/v1/subscriptions".to_owned(), BTreeMap::new()),
            (
                "/v1/subscriptions".to_owned(),
                BTreeMap::from([cursor.clone()])
            ),
            ("/v1/results".to_owned(), BTreeMap::from([cursor, size])),
        ]
    );
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// A cursor that is no cursor stays here, and one that the service refuses is an error of the
/// client and not of the service.
#[tokio::test]
async fn a_wrong_cursor_is_an_invalid_request() {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = seed(harness.pool()).await;
    let (address, seen, task) = start_stub(user).await;
    let app = app(state_with(&harness, Some(address)));

    let long = "a".repeat(513);
    for cursor in ["", "a%26page_size%3D100", "a%2Fb", &long] {
        for list in ["subscriptions", "results"] {
            let path = format!("/v1/channel-digests/{list}?cursor={cursor}");
            let (status, _, body) = get_path(&app, &path).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
            assert_eq!(body["code"], "platform.request.invalid", "{path}");
        }
    }
    assert_eq!(seen.requests.lock().expect("a recorder").len(), 0);

    let path = format!("/v1/channel-digests/subscriptions?cursor={STALE_CURSOR}");
    let (status, _, body) = get_path(&app, &path).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "platform.request.invalid");
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// Whether the document of `state` offers the digests now.
async fn offered(state: &ApiState) -> bool {
    let (status, _, body) = get_path(&app(state.clone()), "/v1/capabilities").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body.get("capabilities")
        .and_then(serde_json::Value::as_array)
        .expect("the names")
        .contains(&"channel_digests.manage".into())
}

/// The digest service with its readiness alone: `answer` to the bearer without an owner, `401` to
/// everything else. It counts the requests.
async fn start_ready_stub(
    answer: Arc<Mutex<StatusCode>>,
) -> (
    std::net::SocketAddr,
    Arc<Mutex<usize>>,
    tokio::task::JoinHandle<()>,
) {
    let count = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&count);
    let router = Router::new().route(
        "/ready",
        get(move |headers: HeaderMap| async move {
            *counted.lock().expect("the count") += 1;
            let bearer = format!("Bearer {SERVICE_SECRET}");
            if headers
                .get("authorization")
                .is_none_or(|value| *value != *bearer)
                || headers.contains_key("x-ratatoskr-owner-id")
            {
                return StatusCode::UNAUTHORIZED;
            }
            *answer.lock().expect("the answer")
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let address = listener.local_addr().expect("a listener address");
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .await
            .expect("the stub serves");
    });
    (address, count, task)
}

/// `channel_digests.manage` follows the last background probe of the service. The document is
/// computed from that and asks nobody.
#[tokio::test]
async fn the_capability_follows_the_last_probe_of_the_digest_service() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let answer = Arc::new(Mutex::new(StatusCode::OK));
    let (address, count, task) = start_ready_stub(Arc::clone(&answer)).await;
    let state = state_with(&harness, Some(address));

    assert!(!offered(&state).await, "nobody has probed the service yet");
    assert_eq!(*count.lock().expect("the count"), 0, "a request probed it");

    state.refresh_channel_digests().await;
    assert!(offered(&state).await);
    assert_eq!(*count.lock().expect("the count"), 1, "a request probed it");

    *answer.lock().expect("the answer") = StatusCode::SERVICE_UNAVAILABLE;
    state.refresh_channel_digests().await;
    assert!(!offered(&state).await, "the service is not ready");

    *answer.lock().expect("the answer") = StatusCode::OK;
    state.refresh_channel_digests().await;
    assert!(offered(&state).await, "the service is back");

    task.abort();
    task.await.expect_err("the stub is aborted");
    state.refresh_channel_digests().await;
    assert!(!offered(&state).await, "nobody listens");
    harness.cleanup().await.expect("cleanup");
}

/// The other conditions: the bus that takes the commands, the database, a configured listener, and
/// the secret that the service accepts.
#[tokio::test]
async fn the_capability_needs_the_bus_the_database_the_listener_and_the_right_secret() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let (address, _, task) = start_ready_stub(Arc::new(Mutex::new(StatusCode::OK))).await;
    let healthy = state_with(&harness, Some(address));
    healthy.refresh_channel_digests().await;
    assert!(offered(&healthy).await);

    let mut without_bus = healthy.clone();
    without_bus.bus_configured = false;
    assert!(!offered(&without_bus).await);

    healthy.health.set_database_reachable(false);
    assert!(!offered(&healthy).await);
    healthy.health.set_database_reachable(true);

    let without_listener = state_with(&harness, None);
    without_listener.refresh_channel_digests().await;
    assert!(!offered(&without_listener).await);

    let mut wrong_secret = state_with(&harness, Some(address));
    wrong_secret.channel_digests = Some(Arc::new(ChannelDigestsClient::new(
        address,
        SecretString::from("another-secret-0123456789"),
    )));
    wrong_secret.refresh_channel_digests().await;
    assert!(!offered(&wrong_secret).await);

    task.abort();
    harness.cleanup().await.expect("cleanup");
}
