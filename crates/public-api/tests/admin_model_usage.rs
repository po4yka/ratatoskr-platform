//! What the models cost, for the owner of the installation (`docs/specs/owner-operational-api.md`).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::Request as Received;
use axum::{Json, Router};
use http::{Request, StatusCode};
use platform_core::config::{GatewayConfig, GatewayRouteClass, GatewayRouteConfig};
use platform_identity::SessionKind;
use platform_persistence::test_support::TestDatabase;
use ratatoskr_operational_contracts::PLATFORM_OWNER_GRANT;
use serde_json::{Value, json};
use tokio::net::TcpListener;

mod common_session;

use common_session::{AUDIENCE, CREDENTIAL, app, now, seed_session, send, state};

const CAPABILITY: &str = "platform.model_usage.inspect";

/// The paths that Knowledge was asked for, without its capability document.
type Asked = Arc<Mutex<Vec<String>>>;

/// A Knowledge that answers every usage read with `status` and `answer`.
async fn knowledge(status: u16, answer: Value) -> (GatewayConfig, Asked) {
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let router = Router::new().fallback(move |request: Received| async move {
        if request.uri().path() == "/v1/capabilities" {
            let document = json!({
                "service": "knowledge",
                "capabilities": ["library.search", "library.read_state"],
            });
            return (StatusCode::OK, Json(document));
        }
        seen.lock()
            .expect("the calls")
            .push(request.uri().to_string());
        let status = StatusCode::from_u16(status).expect("a status");
        (status, Json(answer))
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move { axum::serve(listener, router).await });
    let route = GatewayRouteConfig {
        prefix: "/v1/k".to_owned(),
        listener: address,
        class: Some(GatewayRouteClass::Control),
        capabilities_path: "/v1/capabilities".to_owned(),
        archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
    };
    let config = GatewayConfig {
        routes: BTreeMap::from([("knowledge".to_owned(), route)]),
        ..GatewayConfig::default()
    };
    (config, asked)
}

/// Edge in front of that Knowledge, with a user who is no owner yet.
async fn edge(harness: &TestDatabase, gateway: &GatewayConfig) -> (Router, uuid::Uuid) {
    let user = seed_session(harness.pool(), CREDENTIAL, AUDIENCE, SessionKind::Browser).await;
    let mut state = state(harness);
    state.gateway = platform_public_api::gateway::Gateway::from_config(gateway);
    state.gateway.refresh_capabilities().await;
    (app(state), user)
}

async fn make_owner(harness: &TestDatabase, user: uuid::Uuid) {
    platform_identity::grant::grant(harness.pool(), user, PLATFORM_OWNER_GRANT, now(), None)
        .await
        .expect("the owner grant");
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let request = Request::get(uri)
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .body(Body::empty())
        .expect("a request");
    send(app, request).await
}

fn window(ends_at: &str) -> Value {
    json!({
        "ends_at": ends_at,
        "used_tokens": 1_200_000,
        "allowed_tokens": 10_000_000,
        "used_cost_micro_usd": 350_000,
        "allowed_cost_micro_usd": 5_000_000,
    })
}

fn report() -> Value {
    json!({
        "read_at": "2026-12-26T12:00:00Z",
        "from": "2026-12-25",
        "to": "2026-12-26",
        "recorded_since": "2026-11-02",
        "limits": [{
            "limit": "new_work",
            "purposes": ["inference"],
            "provider": "openrouter",
            "model": "a-model",
            "waiting": 4,
            "day": window("2026-12-27T00:00:00Z"),
            "month": window("2027-01-01T00:00:00Z"),
        }],
        "days": [{
            "date": "2026-12-26",
            "purpose": "a-purpose-of-a-later-release",
            "provider": "openrouter",
            "model": "a-model",
            "calls": 12,
            "input_tokens": 1_000_000,
            "output_tokens": 200_000,
            "cost_micro_usd": 350_000,
        }],
    })
}

#[tokio::test]
async fn the_owner_reads_what_the_models_cost() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (gateway, asked) = knowledge(200, report()).await;
    let (app, user) = edge(&harness, &gateway).await;
    make_owner(&harness, user).await;

    let (status, body) = get(&app, "/v1/admin/model-usage?days=2").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, report());
    let (status, _) = get(&app, "/v1/admin/model-usage").await;
    assert_eq!(status, StatusCode::OK);
    // No tenant: the numbers are of the whole installation.
    assert_eq!(
        *asked.lock().expect("the calls"),
        [
            "/internal/model-usage?days=2",
            "/internal/model-usage?days=31"
        ]
    );
    for query in ["days=0", "days=93", "days=x", "tenant=user"] {
        let (status, _) = get(&app, &format!("/v1/admin/model-usage?{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
    let (_, body) = get(&app, "/v1/capabilities").await;
    assert!(body["capabilities"].to_string().contains(CAPABILITY));
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn nobody_else_learns_a_number() {
    let harness = TestDatabase::create().await.expect("a test database");
    let (gateway, asked) = knowledge(200, report()).await;
    let (app, _) = edge(&harness, &gateway).await;

    let (status, body) = get(&app, "/v1/admin/model-usage").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(asked.lock().expect("the calls").is_empty());
    let (_, body) = get(&app, "/v1/capabilities").await;
    assert!(!body["capabilities"].to_string().contains(CAPABILITY));
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_knowledge_without_an_answer_is_no_empty_report() {
    let harness = TestDatabase::create().await.expect("a test database");
    let unavailable = json!({"error": "model_usage_unavailable"});
    let (gateway, _) = knowledge(503, unavailable).await;
    let (app, user) = edge(&harness, &gateway).await;
    make_owner(&harness, user).await;
    let (status, body) = get(&app, "/v1/admin/model-usage").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "edge.upstream_unavailable");
    harness.cleanup().await.expect("cleanup");

    // Without a route to Knowledge the capability is absent too.
    let harness = TestDatabase::create().await.expect("a test database");
    let (app, user) = edge(&harness, &GatewayConfig::default()).await;
    make_owner(&harness, user).await;
    let (status, _) = get(&app, "/v1/admin/model-usage").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (_, body) = get(&app, "/v1/capabilities").await;
    assert!(!body["capabilities"].to_string().contains(CAPABILITY));
    harness.cleanup().await.expect("cleanup");
}
