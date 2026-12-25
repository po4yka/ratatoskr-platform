//! The reads of Vault through Edge. Vault serves no capability document.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;

use axum::Router;
use axum::body::Body;
use axum::routing::get;
use http::{HeaderMap, Request, StatusCode};
use platform_core::config::{GatewayConfig, GatewayRouteClass, GatewayRouteConfig};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::auth;

mod support;

use support::{AUDIENCE, app, now, send, state};

const CREDENTIAL: &str = "vault-reader-credential-000000000000";

fn read(path: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .body(Body::empty())
        .expect("a request")
}

/// The missing document makes the section of Vault stale and refuses no read. A client can take the
/// section alone as the sign that the deployment routes Vault.
#[tokio::test]
async fn vault_is_relayed_and_listed_without_a_capability_document() {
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

    // Everything but the read is a `404`, `/v1/capabilities` too, as in Vault.
    let vault = Router::new().route(
        "/v1/vault/overview",
        get(|headers: HeaderMap| async move {
            let user = headers["x-ratatoskr-user-id"].to_str().expect("a user id");
            axum::Json(serde_json::json!({ "user": user }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move { axum::serve(listener, vault).await });

    let mut api = state(&harness, "127.0.0.1:9".parse().expect("an address"));
    api.gateway = platform_public_api::gateway::Gateway::from_config(&GatewayConfig {
        routes: BTreeMap::from([(
            "vault".to_owned(),
            GatewayRouteConfig {
                prefix: "/v1/vault".to_owned(),
                listener: address,
                class: Some(GatewayRouteClass::Transfer),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
            },
        )]),
        ..GatewayConfig::default()
    });
    api.gateway.refresh_capabilities().await;
    let app = app(api);

    let (status, body) = send(&app, read("/v1/capabilities")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let section = &body["services"][0];
    assert_eq!(section["service"], "vault", "{body}");
    assert!(section["document"].is_null(), "{body}");
    assert_eq!(section["stale"], true, "{body}");

    let (status, body) = send(&app, read("/v1/vault/overview")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user"], user.to_string());

    harness.cleanup().await.expect("cleanup");
}
