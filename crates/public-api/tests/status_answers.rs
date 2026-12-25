//! What counts as an answer of a connected service in `GET /v1/status`
//! (`docs/specs/public-status-api.md`, "An answer of a service").

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use http::{Request, StatusCode};
use platform_core::config::{GatewayConfig, GatewayRouteClass, GatewayRouteConfig};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::gateway::Gateway;
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;

#[allow(dead_code, reason = "this route has no session")]
mod common_session;

use common_session::{app, send, state};

/// A service that answers each path with the status in `answer` and with no document.
struct Service {
    address: SocketAddr,
    answer: Arc<AtomicU16>,
    task: tokio::task::JoinHandle<()>,
}

impl Service {
    async fn answering(status: StatusCode) -> Self {
        let answer = Arc::new(AtomicU16::new(status.as_u16()));
        let current = Arc::clone(&answer);
        let router = Router::new().fallback(move || {
            let status = StatusCode::from_u16(current.load(Ordering::Acquire));
            async move { status.expect("a status") }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback listener");
        let address = listener.local_addr().expect("an address");
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.expect("a server");
        });
        Self {
            address,
            answer,
            task,
        }
    }

    async fn stop(self) {
        self.task.abort();
        self.task.await.expect_err("the server is aborted");
    }
}

/// Edge that routes `services`, and its cached observations.
struct Edge {
    harness: TestDatabase,
    gateway: Gateway,
    app: Router,
}

impl Edge {
    async fn with(services: &[(&str, SocketAddr)]) -> Self {
        let routes: BTreeMap<_, _> = services
            .iter()
            .map(|(name, listener)| {
                let route = GatewayRouteConfig {
                    prefix: format!("/v1/{name}"),
                    listener: *listener,
                    class: Some(GatewayRouteClass::Control),
                    capabilities_path: "/v1/capabilities".to_owned(),
                    archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
                };
                ((*name).to_owned(), route)
            })
            .collect();
        let gateway = Gateway::from_config(&GatewayConfig {
            routes,
            ..GatewayConfig::default()
        });
        let harness = TestDatabase::create().await.expect("a test database");
        let mut state = state(&harness);
        state.health.set_bus_reachable(true);
        state.gateway = gateway.clone();
        Self {
            harness,
            gateway,
            app: app(state),
        }
    }

    /// The overall state and the connected services, after one more probe.
    async fn status(&self) -> (Value, Value) {
        self.gateway.refresh_capabilities().await;
        let request = Request::builder()
            .uri("/v1/status")
            .body(Body::empty())
            .expect("a request");
        let (status, body) = send(&self.app, request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        (body["state"].clone(), body["components"][3].clone())
    }
}

/// An address on which nothing listens.
async fn nobody() -> SocketAddr {
    let service = Service::answering(StatusCode::OK).await;
    let address = service.address;
    service.stop().await;
    address
}

#[tokio::test]
async fn a_service_without_a_document_is_operational_until_it_stops() {
    let service = Service::answering(StatusCode::NOT_FOUND).await;
    let edge = Edge::with(&[("vault", service.address)]).await;

    let (overall, services) = edge.status().await;
    assert_eq!(overall, "operational", "{services}");
    assert_eq!(services["state"], "operational");
    assert_eq!(services["stale"], false);
    let answered = services["observed_at"].clone();
    assert!(answered.is_string(), "{services}");

    // The document is another matter: there is none, and the section says so.
    let section = &edge.gateway.capabilities().await[0];
    assert!(section.document.is_null() && section.stale);

    service.stop().await;
    let (overall, services) = edge.status().await;
    assert_eq!(overall, "degraded");
    assert_eq!(services["state"], "degraded");
    assert_eq!(services["stale"], true);
    assert_eq!(services["observed_at"], answered);
    edge.harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_service_that_never_answered_is_unknown_beside_one_that_does() {
    let service = Service::answering(StatusCode::NOT_FOUND).await;
    let edge = Edge::with(&[("vault", service.address), ("x", nobody().await)]).await;
    let (overall, services) = edge.status().await;
    assert_eq!(overall, "degraded");
    assert_eq!(services["state"], "unknown");
    assert!(services["observed_at"].is_null(), "{services}");
    edge.harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_server_error_is_no_answer() {
    let service = Service::answering(StatusCode::SERVICE_UNAVAILABLE).await;
    let edge = Edge::with(&[("vault", service.address)]).await;
    let (overall, services) = edge.status().await;
    assert_eq!(overall, "degraded");
    assert_eq!(services["state"], "unknown");

    service.answer.store(404, Ordering::Release);
    assert_eq!(edge.status().await.0, "operational");
    service.answer.store(500, Ordering::Release);
    let (overall, services) = edge.status().await;
    assert_eq!(overall, "degraded");
    assert_eq!(services["state"], "degraded");
    assert_eq!(services["stale"], true);
    edge.harness.cleanup().await.expect("cleanup");
}

/// A service that stops in the middle of an answer. It must not hold up the probes of the others.
#[tokio::test]
async fn an_answer_that_does_not_end_is_no_answer() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let silent = listener.local_addr().expect("an address");
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("a connection");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\nabc")
            .await
            .expect("a part of an answer");
        std::future::pending::<()>().await;
    });
    let service = Service::answering(StatusCode::NOT_FOUND).await;
    let edge = Edge::with(&[("sites", silent), ("vault", service.address)]).await;
    let (_, services) = tokio::time::timeout(Duration::from_secs(12), edge.status())
        .await
        .expect("a probe that ends");
    assert_eq!(services["state"], "unknown");
    assert!(edge.gateway.capabilities().await[1].stale_since.is_some());
    task.abort();
    edge.harness.cleanup().await.expect("cleanup");
}
