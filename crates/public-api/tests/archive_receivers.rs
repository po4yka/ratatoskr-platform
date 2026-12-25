//! When a service counts as a receiver of archives.

#![allow(clippy::expect_used, reason = "assertions in a test binary")]

use std::collections::BTreeMap;

use axum::Router;
use axum::routing::get;
use platform_core::config::{GatewayConfig, GatewayRouteClass, GatewayRouteConfig};
use platform_public_api::gateway::Gateway;
use ratatoskr_ai_archive_contracts::platform_receipt::receipt_capability_document;

/// Whether Edge sends archives of `provider` to a service that answers its probe with `service`.
async fn is_receiver(provider: &str, service: Router) -> bool {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let address = listener.local_addr().expect("an address");
    let task = tokio::spawn(async move { axum::serve(listener, service).await });
    let class = if matches!(provider, "chatgpt" | "claude") {
        GatewayRouteClass::Transfer
    } else {
        GatewayRouteClass::Control
    };
    let gateway = Gateway::from_config(&GatewayConfig {
        routes: BTreeMap::from([(
            provider.to_owned(),
            GatewayRouteConfig {
                prefix: format!("/v1/{provider}"),
                listener: address,
                class: Some(class),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
            },
        )]),
        ..GatewayConfig::default()
    });
    gateway.refresh_capabilities().await;
    let answer = gateway.archive_receiver_available(provider).await;
    task.abort();
    answer
}

fn serving(document: serde_json::Value) -> Router {
    Router::new().route(
        "/v1/capabilities",
        get(move || {
            let document = document.clone();
            async move { axum::Json(document) }
        }),
    )
}

/// D2. A fresh probe is not enough: the receiver is ready only when its capability document says it
/// serves the archive receipt for THIS route.
#[tokio::test]
async fn an_ai_importer_is_a_receiver_only_with_its_own_document() {
    let own = receipt_capability_document("chatgpt");
    assert!(is_receiver("chatgpt", serving(own)).await);
    for wrong in [
        serde_json::json!({}),
        receipt_capability_document("claude"),
        serde_json::json!({ "service": "chatgpt", "capabilities": ["social_export.receipt"] }),
    ] {
        assert!(
            !is_receiver("chatgpt", serving(wrong.clone())).await,
            "{wrong}"
        );
    }
    assert!(
        !is_receiver("chatgpt", Router::new()).await,
        "a 404 on the path"
    );
}

#[tokio::test]
async fn a_social_service_is_a_receiver_only_while_it_names_the_capability() {
    let document = |service: &str, capabilities: &[&str]| serde_json::json!({ "service": service, "capabilities": capabilities });
    for provider in ["instagram", "threads"] {
        let own = document(provider, &["other.thing", "social_export.receipt"]);
        assert!(is_receiver(provider, serving(own)).await, "{provider}");
    }
    for wrong in [
        // The import is switched off.
        document("instagram", &[]),
        document("threads", &["social_export.receipt"]),
        document("instagram", &["ai_archive.receipt"]),
        serde_json::json!({}),
    ] {
        assert!(
            !is_receiver("instagram", serving(wrong.clone())).await,
            "{wrong}"
        );
    }
    assert!(!is_receiver("instagram", Router::new()).await);
}
