//! The read routes of the two archive services and the receipt path beside them on one listener.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::routing::any;
use http::{Request, StatusCode};
use platform_core::config::{GatewayConfig, GatewayRouteClass, GatewayRouteConfig};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::auth;
use uuid::Uuid;

mod support;

use support::{AUDIENCE, app, now, send, state};

const CREDENTIAL: &str = "archive-reader-credential-00000000";
const RECEIPT: &str = "/v1/ai-archives/receipt";

/// One request that a service saw: the service, the method, the path with its query, and the user.
type Seen = (&'static str, String, String, String);

async fn service(name: &'static str, seen: &Arc<Mutex<Vec<Seen>>>) -> std::net::SocketAddr {
    let seen = Arc::clone(seen);
    let router = Router::new().fallback(any(move |request: axum::extract::Request| {
        let seen = Arc::clone(&seen);
        async move {
            let user = request
                .headers()
                .get("x-ratatoskr-user-id")
                .map(|value| value.to_str().expect("a user id").to_owned());
            seen.lock().expect("the record").push((
                name,
                request.method().to_string(),
                request.uri().to_string(),
                user.unwrap_or_default(),
            ));
            axum::Json(serde_json::json!({"service": name}))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move { axum::serve(listener, router).await });
    address
}

async fn fixture() -> (TestDatabase, Uuid, Router, Arc<Mutex<Vec<Seen>>>) {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = platform_identity::user::create_user(harness.pool(), now())
        .await
        .expect("a user")
        .user_id;
    platform_identity::session::create_session(
        harness.pool(),
        &platform_identity::NewSession {
            user_id: user,
            kind: platform_identity::SessionKind::Browser,
            device_id: None,
            audience: AUDIENCE,
            token: Some(auth::credential_digest(CREDENTIAL)),
            issued_at: now(),
            expires_at: now() + jiff::SignedDuration::from_hours(1),
        },
    )
    .await
    .expect("a session");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut routes = BTreeMap::new();
    for name in ["chatgpt", "claude"] {
        routes.insert(
            name.to_owned(),
            GatewayRouteConfig {
                prefix: format!("/v1/{name}"),
                listener: service(name, &seen).await,
                class: Some(GatewayRouteClass::Transfer),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: RECEIPT.to_owned(),
            },
        );
    }
    let mut api = state(&harness, "127.0.0.1:9".parse().expect("an address"));
    api.gateway = platform_public_api::gateway::Gateway::from_config(&GatewayConfig {
        routes,
        ..GatewayConfig::default()
    });
    api.gateway.refresh_capabilities().await;
    seen.lock().expect("the record").clear();
    api.health.set_archive_receipt_ready("claude", true);
    api.health.set_archive_report_ready("claude", true);
    (harness, user, app(api), seen)
}

fn request(method: &str, path: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .header("x-ratatoskr-user-id", Uuid::nil().to_string())
        .header("content-type", "application/zip")
        .header("idempotency-key", "a-key")
        .body(Body::from("PK"))
        .expect("a request")
}

/// A read reaches the listener of its own service, with the user of the session and not the one that
/// the client names.
#[tokio::test]
async fn a_read_reaches_the_service_of_its_prefix_with_the_session_user() {
    let (harness, user, app, seen) = fixture().await;

    for name in ["chatgpt", "claude"] {
        let path = format!("/v1/{name}/conversations?limit=5&offset=10");
        let (status, body) = send(&app, request("GET", &path)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["service"], name);
        assert_eq!(
            seen.lock()
                .expect("the record")
                .drain(..)
                .collect::<Vec<_>>(),
            [(name, "GET".to_owned(), path, user.to_string())]
        );
    }

    let anonymous = Request::builder()
        .uri("/v1/chatgpt/conversations")
        .body(Body::empty())
        .expect("a request");
    assert_eq!(send(&app, anonymous).await.0, StatusCode::UNAUTHORIZED);
    assert!(seen.lock().expect("the record").is_empty());

    harness.cleanup().await.expect("cleanup");
}

/// A client takes the section of a service as the sign that the deployment routes it.
#[tokio::test]
async fn each_routed_archive_service_has_its_section_in_the_capabilities() {
    let (harness, _, app, _) = fixture().await;

    let (status, body) = send(&app, request("GET", "/v1/capabilities")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sections: Vec<_> = body["services"]
        .as_array()
        .expect("the sections")
        .iter()
        .map(|section| {
            (
                section["service"].clone(),
                section["document"]["service"].clone(),
                section["stale"].clone(),
            )
        })
        .collect();
    assert_eq!(
        sections,
        ["chatgpt", "claude"].map(|name| (name.into(), name.into(), false.into())),
        "{body}"
    );

    harness.cleanup().await.expect("cleanup");
}

/// The receipt path is on the same listener as the reads, and only Edge itself calls it. No spelling
/// of a public path arrives there, or at a path that a service could resolve to it.
#[tokio::test]
async fn no_public_path_reaches_the_archive_receipt() {
    let (harness, _, app, seen) = fixture().await;

    for name in ["chatgpt", "claude"] {
        for path in [
            RECEIPT.to_owned(),
            format!("{RECEIPT}/"),
            format!("/v1/{name}/../ai-archives/receipt"),
            format!("/v1/{name}/../../v1/ai-archives/receipt"),
            format!("/v1/{name}/%2e%2e/ai-archives/receipt"),
            format!("/v1/{name}/%2E%2E%2Fai-archives/receipt"),
            format!("/v1/{name}/x/..%2F..%2Fai-archives%2Freceipt"),
            format!("/v1/{name}/x\\..\\..\\ai-archives\\receipt"),
        ] {
            for method in ["GET", "POST", "PUT"] {
                let (status, _) = send(&app, request(method, &path)).await;
                assert!(status.is_client_error(), "{method} {path}: {status}");
            }
        }
    }
    assert_eq!(*seen.lock().expect("the record"), []);

    harness.cleanup().await.expect("cleanup");
}
