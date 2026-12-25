//! Edge gateway acceptance tests.
//!
//! These tests use loopback HTTP servers rather than a mock client so they exercise the public
//! authentication extractor, route matching, streaming body forwarding and the actual hyper
//! transport Edge uses in production.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::routing::any;
use futures_util::StreamExt as _;
use http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt as _;
use platform_core::RuntimeRole;
use platform_core::config::{GatewayConfig, GatewayRouteClass, GatewayRouteConfig, PublicConfig};
use platform_http::{HttpState, RuntimeState};
use platform_identity::{NewSession, SessionKind};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::{ApiState, auth};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tower::ServiceExt as _;

const AUDIENCE: &str = "edge";
const CREDENTIAL: &str = "gateway-credential-000000000000";

/// The handlers read the wall clock themselves — the API state carries no clock — so a session
/// or grant seeded here has to be minted on that same clock to be live when the handler checks it.
fn now() -> jiff::Timestamp {
    jiff::Timestamp::now() // wall-clock: the handlers under test read the clock themselves
}

async fn seed(pool: &sqlx::PgPool) {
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
}

fn gateway(listener: std::net::SocketAddr, class: GatewayRouteClass) -> GatewayConfig {
    GatewayConfig {
        routes: BTreeMap::from([(
            "knowledge".to_owned(),
            GatewayRouteConfig {
                prefix: "/v1/k".to_owned(),
                listener,
                class: Some(class),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
            },
        )]),
        ..GatewayConfig::default()
    }
}

fn with_control_budget(
    mut gateway: GatewayConfig,
    max_body_bytes: u64,
    response_timeout_seconds: u64,
) -> GatewayConfig {
    gateway.budgets.control.max_body_bytes = max_body_bytes;
    gateway.budgets.control.response_timeout_seconds = response_timeout_seconds;
    gateway
}

fn app(harness: &TestDatabase, gateway: GatewayConfig, request_timeout_seconds: u64) -> Router {
    app_with_limit(harness, gateway, request_timeout_seconds, 4 * 1_048_576)
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "test call sites construct a distinct route table for each fixture"
)]
fn app_with_limit(
    harness: &TestDatabase,
    gateway: GatewayConfig,
    request_timeout_seconds: u64,
    max_body_bytes: u64,
) -> Router {
    let health = Arc::new(RuntimeState::new(RuntimeRole::Edge));
    health.set_database_reachable(true);
    let mut state = ApiState::new(harness.database.clone(), AUDIENCE, health, true);
    state.gateway = platform_public_api::gateway::Gateway::from_config(&gateway);
    let config = PublicConfig {
        bind: "127.0.0.1:0".parse().expect("a socket address"),
        request_timeout_seconds,
        max_body_bytes,
        max_concurrent_requests: 64,
        actor_requests_per_minute: 120,
    };
    platform_http::observe::public_router(
        Arc::new(HttpState::new(RuntimeRole::Edge)),
        &config,
        platform_public_api::routes(Arc::new(state)),
    )
}

async fn stub(router: Router) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let address = listener.local_addr().expect("a listener address");
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .await
            .expect("the fixture server serves");
    });
    (address, task)
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = app.clone().oneshot(request).await.expect("a response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("a response body")
        .to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, body)
}

fn request(credential: Option<&str>, body: Body) -> Request<Body> {
    let mut request = Request::builder().method("POST").uri("/v1/k/search");
    if let Some(credential) = credential {
        request = request.header("authorization", format!("Bearer {credential}"));
    }
    request.body(body).expect("a request")
}

/// A service that refuses a request by its headers does not read the body, and its answer still
/// reaches the client.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_before_the_body_is_read_is_relayed() {
    let (address, task) = stub(Router::new().route(
        "/v1/k/search",
        axum::routing::post(|_: Request<Body>| async {
            (
                StatusCode::CONFLICT,
                axum::Json(serde_json::json!({
                    "code": "knowledge.refused", "message": "Refused.", "retryable": false,
                })),
            )
        }),
    ))
    .await;
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let app = app(&harness, gateway(address, GatewayRouteClass::Transfer), 30);

    for attempt in 0..20 {
        let body = Body::from_stream(futures_util::stream::iter(
            (0..48).map(|_| Ok::<_, std::io::Error>(vec![7_u8; 64 * 1024])),
        ));
        let (status, answer) = send(&app, request(Some(CREDENTIAL), body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "attempt {attempt}: {answer}");
        assert_eq!(answer["code"], "knowledge.refused");
    }

    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// The same over a real connection of the client, with the largest chunk of an upload: neither of the
/// two connections may lose the refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_of_a_service_reaches_a_client_that_still_sends() {
    let (service, service_task) = stub(Router::new().route(
        "/v1/k/search",
        axum::routing::post(|_: Request<Body>| async {
            (
                StatusCode::CONFLICT,
                axum::Json(serde_json::json!({
                    "code": "knowledge.refused", "message": "Refused.", "retryable": false,
                })),
            )
        }),
    ))
    .await;
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let mut gateway = gateway(service, GatewayRouteClass::Control);
    gateway.budgets.control.max_body_bytes = 32 * 1024 * 1024;
    let (edge, edge_task) = stub(app_with_limit(&harness, gateway, 30, 32 * 1024 * 1024)).await;
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http::<Body>();

    for attempt in 0..10 {
        let frame = axum::body::Bytes::from(vec![7_u8; 64 * 1024]);
        let body = Body::from_stream(futures_util::stream::iter(
            (0..256).map(move |_| Ok::<_, std::io::Error>(frame.clone())),
        ));
        let mut request = request(Some(CREDENTIAL), body);
        *request.uri_mut() = format!("http://{edge}/v1/k/search").parse().expect("a URI");
        let started = std::time::Instant::now(); // wall-clock: the time over real sockets counts.
        let response = client.request(request).await;
        let status = response.map(|response| response.status());
        assert_eq!(status.ok(), Some(StatusCode::CONFLICT), "attempt {attempt}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    edge_task.abort();
    service_task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// A server may ignore `Expect`. It gets the body after ten seconds.
#[tokio::test]
async fn a_service_that_never_asks_for_the_body_gets_it_all_the_same() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let address = listener.local_addr().expect("an address");
    let service = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("a connection");
        let mut received = Vec::new();
        let mut buffer = vec![0; 64 * 1024];
        let whole = |received: &[u8]| {
            let head = received.windows(4).position(|end| end == b"\r\n\r\n");
            head.is_some_and(|head| received.len() >= head + 4 + 200_000)
        };
        while !whole(&received) {
            let read = stream.read(&mut buffer).await.expect("bytes");
            assert_ne!(read, 0, "the connection ended early");
            received.extend_from_slice(&buffer[..read]);
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}")
            .await
            .expect("an answer");
        let head = String::from_utf8_lossy(&received).to_ascii_lowercase();
        head.matches("expect: 100-continue").count()
    });
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let app = app(&harness, gateway(address, GatewayRouteClass::Transfer), 60);

    // The header of the client is replaced and not doubled.
    let mut request = request(Some(CREDENTIAL), Body::from(vec![0xFF_u8; 200_000]));
    request
        .headers_mut()
        .insert("expect", "100-continue".parse().expect("a value"));
    let (status, body) = send(&app, request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(service.await.expect("the service"), 1);

    harness.cleanup().await.expect("cleanup");
}

/// Authentication is an Edge responsibility: without a valid session no bytes reach the service.
#[tokio::test]
async fn unauthenticated_gateway_request_never_calls_downstream() {
    let (called_tx, mut called_rx) = mpsc::channel::<()>(1);
    let (address, task) = stub(Router::new().route(
        "/v1/k/search",
        any(move || {
            let called_tx = called_tx.clone();
            async move {
                called_tx.send(()).await.expect("record downstream call");
                StatusCode::OK
            }
        }),
    ))
    .await;
    let harness = TestDatabase::create().await.expect("a test database");
    let app = app(&harness, gateway(address, GatewayRouteClass::Control), 15);

    let (status, body) = send(&app, request(None, Body::empty())).await;

    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "platform.auth.unauthenticated");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), called_rx.recv())
            .await
            .is_err(),
        "an unauthenticated request reached the downstream"
    );
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// A plaintext downstream error is not a public contract response and must never escape Edge.
#[tokio::test]
async fn nonconforming_downstream_error_becomes_an_edge_error_envelope() {
    let (address, task) = stub(Router::new().route(
        "/v1/k/search",
        any(|| async { (StatusCode::IM_A_TEAPOT, "not a Ratatoskr envelope") }),
    ))
    .await;
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let app = app(&harness, gateway(address, GatewayRouteClass::Control), 15);

    let (status, body) = send(&app, request(Some(CREDENTIAL), Body::empty())).await;

    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["code"], "edge.upstream_invalid_response");
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// R3-03. Edge authenticates before it forwards and sends the service no `Authorization`, so a
/// service's own 401 or 407 is a deployment fault. Relayed, it would read to a client as its own
/// credential being rejected.
#[tokio::test]
async fn an_upstream_401_is_answered_502() {
    upstream_status_is_answered_502(StatusCode::UNAUTHORIZED).await;
}

#[tokio::test]
async fn an_upstream_407_is_answered_502() {
    upstream_status_is_answered_502(StatusCode::PROXY_AUTHENTICATION_REQUIRED).await;
}

async fn upstream_status_is_answered_502(upstream: StatusCode) {
    let (address, task) = stub(Router::new().route(
        "/v1/k/search",
        any(move || async move {
            (
                upstream,
                axum::Json(serde_json::json!({
                    "code": "knowledge.auth.unauthenticated",
                    "message": "The service did not recognise the caller.",
                    "retryable": false,
                })),
            )
        }),
    ))
    .await;
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let app = app(&harness, gateway(address, GatewayRouteClass::Control), 15);

    let (status, body) = send(&app, request(Some(CREDENTIAL), Body::empty())).await;

    assert_eq!(status, StatusCode::BAD_GATEWAY, "{upstream}: {body}");
    assert_eq!(
        body.get("code").and_then(serde_json::Value::as_str),
        Some("edge.upstream_invalid_response")
    );
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// A listener that refuses connections is a truthful retryable service unavailability, never 200.
#[tokio::test]
async fn refused_downstream_connection_is_a_truthful_503() {
    let unavailable = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let address = unavailable.local_addr().expect("a listener address");
    drop(unavailable);
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let app = app(&harness, gateway(address, GatewayRouteClass::Control), 15);

    let (status, body) = send(&app, request(Some(CREDENTIAL), Body::empty())).await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "edge.upstream_unavailable");
    harness.cleanup().await.expect("cleanup");
}

/// Edge removes caller-controlled credentials and reserved headers, then mints exactly the three
/// bounded claims the loopback service may trust.
#[tokio::test]
async fn edge_mints_bounded_identity_claims_and_strips_hop_headers() {
    let (headers_tx, mut headers_rx) = mpsc::channel::<HeaderMap>(1);
    let (address, task) = stub(Router::new().route(
        "/v1/k/search",
        any(move |request: axum::extract::Request| {
            let headers_tx = headers_tx.clone();
            async move {
                headers_tx
                    .send(request.headers().clone())
                    .await
                    .expect("record downstream headers");
                StatusCode::NO_CONTENT
            }
        }),
    ))
    .await;
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let app = app(&harness, gateway(address, GatewayRouteClass::Control), 15);
    let request = Request::builder()
        .method("POST")
        .uri("/v1/k/search")
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .header("cookie", "session=forged")
        .header("x-ratatoskr-user-id", "forged")
        .header("connection", "x-remove-me")
        .header("x-remove-me", "forged")
        .body(Body::empty())
        .expect("a request");

    let (status, _) = send(&app, request).await;
    let headers = headers_rx.recv().await.expect("one downstream call");

    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(headers.get("authorization").is_none());
    assert!(headers.get("cookie").is_none());
    assert!(headers.get("x-remove-me").is_none());
    assert!(headers.get("x-ratatoskr-user-id").is_some());
    assert!(headers.get("x-correlation-id").is_some());
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// A class body limit is enforced after the broad public listener limit and before the downstream
/// sees a request, so a transfer-sized listener cannot accidentally make control routes unbounded.
#[tokio::test]
async fn route_class_body_budget_refuses_before_calling_downstream() {
    let (called_tx, mut called_rx) = mpsc::channel::<()>(1);
    let (address, task) = stub(Router::new().route(
        "/v1/k/search",
        any(move || {
            let called_tx = called_tx.clone();
            async move {
                called_tx.send(()).await.expect("record downstream call");
                StatusCode::OK
            }
        }),
    ))
    .await;
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let gateway = with_control_budget(gateway(address, GatewayRouteClass::Control), 1024, 15);
    let app = app(&harness, gateway, 15);
    let body = vec![b'x'; 1025];
    let request = Request::builder()
        .method("POST")
        .uri("/v1/k/search")
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .header("content-length", body.len())
        .body(Body::from(body))
        .expect("a request");

    let (status, body) = send(&app, request).await;

    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["code"], "platform.request.payload_too_large");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), called_rx.recv())
            .await
            .is_err(),
        "an oversized request reached the downstream"
    );
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// The route class owns a downstream-header timeout, and tells a caller that the *service* was
/// slow rather than blaming the client with a 408 or pretending success.
#[tokio::test]
async fn slow_downstream_is_a_route_budget_504() {
    let (address, task) = stub(Router::new().route(
        "/v1/k/search",
        any(|| async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            StatusCode::OK
        }),
    ))
    .await;
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let gateway = with_control_budget(gateway(address, GatewayRouteClass::Control), 1024, 1);
    let app = app(&harness, gateway, 2);

    let (status, body) = send(&app, request(Some(CREDENTIAL), Body::empty())).await;

    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(body["code"], "edge.upstream_timeout");
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// Downstream hop-by-hop and reserved headers, and a cookie for the origin of Edge, cannot cross the loopback trust boundary back to a
/// client. End-to-end headers survive unchanged.
#[tokio::test]
async fn downstream_hop_headers_are_not_exposed_to_clients() {
    let (address, task) = stub(Router::new().route(
        "/v1/k/search",
        any(|| async {
            let mut response = axum::response::Response::new(Body::from("ok"));
            response
                .headers_mut()
                .insert("connection", "x-upstream-only".parse().expect("a header"));
            response
                .headers_mut()
                .insert("x-upstream-only", "no".parse().expect("a header"));
            response
                .headers_mut()
                .insert("x-ratatoskr-user-id", "forged".parse().expect("a header"));
            response
                .headers_mut()
                .insert("x-domain-trace", "kept".parse().expect("a header"));
            response.headers_mut().insert(
                "set-cookie",
                "__Host-ratatoskr-session=x".parse().expect("a header"),
            );
            response
        }),
    ))
    .await;
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let app = app(&harness, gateway(address, GatewayRouteClass::Control), 15);

    let response = app
        .oneshot(request(Some(CREDENTIAL), Body::empty()))
        .await
        .expect("a response");

    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get("connection").is_none());
    assert!(response.headers().get("x-upstream-only").is_none());
    assert!(response.headers().get("x-ratatoskr-user-id").is_none());
    assert!(response.headers().get("set-cookie").is_none());
    assert_eq!(response.headers()["x-domain-trace"], "kept");
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// A fixture sends two SSE events apart. Edge must return the first event before the second exists,
/// preserve their order, and not collect the body before giving the caller its response.
#[tokio::test]
async fn sse_pass_through_preserves_event_order_and_flush_timing() {
    let (address, task) = stub(Router::new().route(
        "/v1/k/events",
        any(|| async {
            let stream = async_stream::stream! {
                yield Ok::<_, std::convert::Infallible>(axum::body::Bytes::from_static(b"event: one\ndata: 1\n\n"));
                tokio::time::sleep(Duration::from_millis(120)).await;
                yield Ok::<_, std::convert::Infallible>(axum::body::Bytes::from_static(b"event: two\ndata: 2\n\n"));
            };
            (
                [("content-type", "text/event-stream"), ("cache-control", "no-cache")],
                Body::from_stream(stream),
            )
        }),
    ))
    .await;
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let app = app(&harness, gateway(address, GatewayRouteClass::Stream), 300);
    let request = Request::builder()
        .method("GET")
        .uri("/v1/k/events")
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .body(Body::empty())
        .expect("a request");
    let started = tokio::time::Instant::now();

    let response = app.oneshot(request).await.expect("a response");
    let mut body = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_millis(60), body.next())
        .await
        .expect("the first SSE event flushes promptly")
        .expect("a first chunk")
        .expect("a valid first chunk");
    assert!(started.elapsed() < Duration::from_millis(80));
    assert_eq!(first.as_ref(), b"event: one\ndata: 1\n\n");
    assert!(
        tokio::time::timeout(Duration::from_millis(40), body.next())
            .await
            .is_err(),
        "the proxy buffered until the delayed second event"
    );
    let second = tokio::time::timeout(Duration::from_millis(160), body.next())
        .await
        .expect("the delayed event arrives")
        .expect("a second chunk")
        .expect("a valid second chunk");
    assert_eq!(second.as_ref(), b"event: two\ndata: 2\n\n");
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// Capability aggregation retains the last service-owned document and marks its timestamp stale
/// when the next loopback refresh cannot connect; it never replaces failure with an empty success.
#[tokio::test]
async fn capability_aggregation_marks_a_failed_refresh_stale() {
    let (address, task) = stub(Router::new().route(
        "/v1/capabilities",
        any(|| async { axum::Json(serde_json::json!({"features": ["search"]})) }),
    ))
    .await;
    let gateway = platform_public_api::gateway::Gateway::from_config(&gateway(
        address,
        GatewayRouteClass::Control,
    ));

    gateway.refresh_capabilities().await;
    let fresh = gateway.capabilities().await;
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].document["features"], serde_json::json!(["search"]));
    assert!(!fresh[0].stale);
    assert!(fresh[0].observed_at.is_some());
    task.abort();
    task.await.expect_err("fixture task is aborted");

    gateway.refresh_capabilities().await;
    let stale = gateway.capabilities().await;
    assert!(stale[0].stale);
    assert!(stale[0].observed_at.is_some());
    assert!(stale[0].stale_since.is_some());
    assert_eq!(stale[0].document["features"], serde_json::json!(["search"]));
}

/// Two independent domain listeners are composed under one public Edge listener; a request cannot
/// cross from one configured prefix to the other's internal listener.
#[tokio::test]
async fn two_downstream_services_are_routed_by_their_public_prefixes() {
    let (knowledge_address, knowledge_task) = stub(Router::new().route(
        "/v1/k/search",
        any(|| async { (StatusCode::OK, "knowledge") }),
    ))
    .await;
    let (github_address, github_task) =
        stub(Router::new().route("/v1/gh/repos", any(|| async { (StatusCode::OK, "github") })))
            .await;
    let mut routes = gateway(knowledge_address, GatewayRouteClass::Control).routes;
    routes.insert(
        "github".to_owned(),
        GatewayRouteConfig {
            prefix: "/v1/gh".to_owned(),
            listener: github_address,
            class: Some(GatewayRouteClass::Control),
            capabilities_path: "/v1/capabilities".to_owned(),
            archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
        },
    );
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let app = app(
        &harness,
        GatewayConfig {
            routes,
            ..GatewayConfig::default()
        },
        15,
    );
    for path in ["/v1/k/search", "/v1/gh/repos"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("authorization", format!("Bearer {CREDENTIAL}"))
                    .body(Body::empty())
                    .expect("a request"),
            )
            .await
            .expect("a response");
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
    knowledge_task.abort();
    github_task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// Workspace task 4.3 of `add-site-publications` (SITE-025), the Platform half: the internal
/// routes of the notes service (`/internal/…` on its listener) are not reachable from the public
/// listener. A path under `/internal/`, a notes path that names `internal`, and an encoded or plain
/// dot segment that would lead from `/v1/notes/` to `/internal/` reach the stub notes service never.
#[tokio::test]
async fn no_public_path_reaches_notes_internal() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let received = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let record = Arc::clone(&received);
    let (listener, _server) = stub(Router::new().route(
        "/{*rest}",
        any(move |request: axum::extract::Request| {
            let record = Arc::clone(&record);
            async move {
                record
                    .lock()
                    .expect("the record")
                    .push(request.uri().to_string());
                StatusCode::OK
            }
        }),
    ))
    .await;
    let notes = GatewayConfig {
        routes: BTreeMap::from([(
            "notes".to_owned(),
            GatewayRouteConfig {
                prefix: "/v1/notes".to_owned(),
                listener,
                class: Some(GatewayRouteClass::Control),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
            },
        )]),
        ..GatewayConfig::default()
    };
    let app = app(&harness, notes, 30);

    for path in [
        "/internal/index",
        "/v1/notes/internal/index",
        "/v1/notes/internal",
        "/v1/notes/../internal/index",
        "/v1/notes/%2e%2e/internal/index",
        "/v1/notes/%2E%2E%2Finternal/index",
        "/v1/notes/connections/..%2F..%2F..%2Finternal/index",
        // Review L1 of SITE-027: a literal backslash is a separator too.
        "/v1/notes/x\\..\\internal/index",
    ] {
        for method in ["GET", "POST"] {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {CREDENTIAL}"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .expect("a request");
            let (status, _) = send(&app, request).await;
            assert!(
                status.is_client_error(),
                "{method} {path} must be refused at Edge, not {status}"
            );
        }
    }
    assert_eq!(
        received.lock().expect("the record").as_slice(),
        &[] as &[String],
        "a public path reached the notes service"
    );

    harness.cleanup().await.expect("cleanup");
}
