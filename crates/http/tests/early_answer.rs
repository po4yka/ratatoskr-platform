//! An answer that is ready before its request has arrived, over real sockets.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::routing::post;
use http::StatusCode;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use platform_core::config::PublicConfig;
use platform_core::{FailureKind, RuntimeRole};
use platform_http::{HttpState, Served, public_router, serve};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const CHUNK: usize = 16 * 1024 * 1024;

/// A listener whose one route refuses a request without looking at its body, as a session that has
/// ended does.
async fn refusing(max_body_bytes: u64) -> (Served, std::net::SocketAddr) {
    let config = PublicConfig {
        bind: "127.0.0.1:0".parse().expect("an address"),
        request_timeout_seconds: 30,
        max_body_bytes,
        max_concurrent_requests: 64,
        actor_requests_per_minute: 120,
    };
    let routes = Router::new()
        .route(
            "/chunk",
            post(|_: Request| async { platform_http::reject(FailureKind::Unauthenticated) }),
        )
        .route(
            "/read",
            post(|body: Bytes| async move { body.len().to_string() })
                .layer(axum::extract::DefaultBodyLimit::disable()),
        );
    let app = public_router(Arc::new(HttpState::new(RuntimeRole::Edge)), &config, routes);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let address = listener.local_addr().expect("an address");
    (serve(listener, app), address)
}

/// A body that arrives in frames, as a proxy sends it.
fn streamed(bytes: usize) -> Body {
    let frame = Bytes::from(vec![7_u8; 64 * 1024]);
    let frames = bytes / frame.len();
    Body::from_stream(futures_util::stream::iter(
        (0..frames).map(move |_| Ok::<_, std::io::Error>(frame.clone())),
    ))
}

async fn send(
    address: std::net::SocketAddr,
    path: &str,
    bytes: usize,
) -> Result<StatusCode, String> {
    let client = Client::builder(TokioExecutor::new()).build_http::<Body>();
    let request = http::Request::post(format!("http://{address}{path}"))
        .header("content-length", bytes)
        .body(streamed(bytes))
        .expect("a request");
    client
        .request(request)
        .await
        .map(|response| response.status())
        .map_err(|error| format!("{error:?}"))
}

/// A client that renews its session does so on the `401` alone, so the `401` has to arrive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_that_needs_no_body_reaches_a_client_that_still_sends_a_chunk() {
    let (_served, address) = refusing(u64::MAX).await;
    for attempt in 0..20 {
        assert_eq!(
            send(address, "/chunk", CHUNK).await,
            Ok(StatusCode::UNAUTHORIZED),
            "attempt {attempt}"
        );
    }
}

/// The refusal of a declared length comes from a layer that never sees the body.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_above_the_limit_of_the_route_gets_its_413() {
    let (_served, address) = refusing(1024 * 1024).await;
    for attempt in 0..20 {
        assert_eq!(
            send(address, "/chunk", CHUNK).await,
            Ok(StatusCode::PAYLOAD_TOO_LARGE),
            "attempt {attempt}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_that_is_read_is_answered_as_before() {
    let (_served, address) = refusing(u64::MAX).await;
    assert_eq!(send(address, "/read", CHUNK).await, Ok(StatusCode::OK));
}

/// Sends the head of a request and `sent` bytes, and then nothing. Returns the first line of the
/// answer and how long it took.
async fn stalled(declared: u64, sent: usize) -> (String, Duration) {
    let (_served, address) = refusing(u64::MAX).await;
    let mut stream = TcpStream::connect(address).await.expect("a connection");
    let head = format!("POST /chunk HTTP/1.1\r\nhost: edge\r\ncontent-length: {declared}\r\n\r\n");
    stream.write_all(head.as_bytes()).await.expect("the head");
    stream.write_all(&vec![7; sent]).await.expect("some bytes");
    let started = std::time::Instant::now(); // wall-clock: the bound is a time on a real socket.
    let mut answer = vec![0; 12];
    stream.read_exact(&mut answer).await.expect("an answer");
    let answer = String::from_utf8(answer).expect("text");
    (answer, started.elapsed())
}

/// Nothing is gained by reading a part of a body that is too large to be read whole.
#[tokio::test]
async fn a_body_that_is_too_large_to_wait_for_is_refused_at_once() {
    let (answer, waited) = stalled(64 * 1024 * 1024 + 1, 0).await;
    assert_eq!(answer, "HTTP/1.1 401");
    assert!(waited < Duration::from_secs(2), "{waited:?}");
}

#[tokio::test]
async fn a_client_that_stops_sending_is_answered_after_ten_seconds() {
    let (answer, waited) = stalled(1024 * 1024, 1000).await;
    assert_eq!(answer, "HTTP/1.1 401");
    assert!(
        (Duration::from_secs(9)..Duration::from_secs(15)).contains(&waited),
        "{waited:?}"
    );
}
