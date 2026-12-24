//! One accepted analysis and its document (`docs/specs/library-api.md`).

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, RawQuery};
use axum::routing::get;
use axum::{Json, Router};
use http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt as _;
use platform_core::RuntimeRole;
use platform_core::config::{GatewayConfig, GatewayRouteClass, GatewayRouteConfig, PublicConfig};
use platform_http::{HttpState, RuntimeState};
use platform_identity::{NewSession, SessionKind};
use platform_persistence::test_support::TestDatabase;
use platform_public_api::{ApiState, auth};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt as _;
use uuid::Uuid;

const AUDIENCE: &str = "edge";
const CREDENTIAL: &str = "reader-credential-0000000000000";

/// The handlers read the wall clock themselves — the API state carries no clock — so a session
/// or grant seeded here has to be minted on that same clock to be live when the handler checks it.
fn now() -> jiff::Timestamp {
    jiff::Timestamp::now() // wall-clock: the handlers under test read the clock themselves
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

fn gateway(listener: std::net::SocketAddr) -> GatewayConfig {
    GatewayConfig {
        routes: BTreeMap::from([(
            "knowledge".to_owned(),
            GatewayRouteConfig {
                prefix: "/v1/k".to_owned(),
                listener,
                class: Some(GatewayRouteClass::Control),
                capabilities_path: "/v1/capabilities".to_owned(),
                archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
            },
        )]),
        ..GatewayConfig::default()
    }
}

fn app(harness: &TestDatabase, gateway: &GatewayConfig) -> Router {
    let health = Arc::new(RuntimeState::new(RuntimeRole::Edge));
    health.set_database_reachable(true);
    let mut state = ApiState::new(harness.database.clone(), AUDIENCE, health, true);
    state.gateway = platform_public_api::gateway::Gateway::from_config(gateway);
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

fn read(uri: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .header("x-ratatoskr-user-id", Uuid::nil().to_string())
        .body(Body::empty())
        .expect("a request")
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, serde_json::Value) {
    let response = app.clone().oneshot(request).await.expect("a response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("a response body")
        .to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, headers, body)
}

/// What the stub saw: the path and the raw query of each call.
type Calls = Arc<Mutex<Vec<String>>>;

const ANALYSIS: &str = "019d3d22-7631-74b0-beb2-98bf7619e5c1";

/// A Knowledge stub with one analysis of `owner`; everything else is its scoped absence.
fn knowledge(owner: Uuid, analysis: Value, page: Value) -> (Router, Calls) {
    let calls = Calls::default();
    let answer = move |owned: Value, calls: Calls, path: &'static str| {
        get(
            move |Path(id): Path<String>, RawQuery(query): RawQuery| async move {
                let query = query.unwrap_or_default();
                calls
                    .lock()
                    .expect("the calls")
                    .push(format!("{path} {id} {query}"));
                if id == ANALYSIS && query.starts_with(&format!("tenant=user%3A{owner}")) {
                    (StatusCode::OK, Json(owned))
                } else {
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"error": "analysis_not_found"})),
                    )
                }
            },
        )
    };
    let router = Router::new()
        .route(
            "/internal/analyses/{analysis_id}",
            answer(analysis, Arc::clone(&calls), "analysis"),
        )
        .route(
            "/internal/analyses/{analysis_id}/document",
            answer(page, Arc::clone(&calls), "document"),
        );
    (router, calls)
}

/// A source of `owner` with an analysis.
const SOURCE: &str = "019d3d22-7631-74b0-beb2-98bf7619e5d1";

/// A Knowledge stub that knows the analysis of one post of `owner`.
fn sources(owner: Uuid, answer: Value) -> (Router, Calls) {
    let calls = Calls::default();
    let seen = Arc::clone(&calls);
    let known = format!("tenant=user%3A{owner}&family=social&source_id={SOURCE}");
    let route = get(move |RawQuery(query): RawQuery| async move {
        let query = query.unwrap_or_default();
        let found = query == known;
        seen.lock().expect("the calls").push(query);
        if found {
            (StatusCode::OK, Json(answer))
        } else {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "analysis_waits"})),
            )
        }
    });
    let router = Router::new().route("/internal/analyses/by-source", route);
    (router, calls)
}

/// An analysis in the shape of `docs/specs/analysis-read.md` of the Knowledge service.
fn stored_analysis() -> Value {
    json!({
        "analysis_id": ANALYSIS,
        "family": "article",
        "contract_version": "article_v1",
        "prompt_version": "article-prompt-3",
        "context_builder_version": "context-2",
        "provider": "openrouter",
        "model": "example/model",
        "owner_context": "must-not-cross-edge",
        "document_id": "019d3d22-7631-74b0-beb2-98bf7619e5c2",
        "title": null,
        "analyzed_at": "2026-12-24T10:00:00.123456Z",
        "result": {"summary": "Short", "key_points": [{"text": "One"}]},
        "citations": [{"path": "/key_points/0", "block_id": "b-1"}],
        "tags": [{"tag_id": "019d3d22-7631-74b0-beb2-98bf7619e5a1", "name": "Rust"}],
        "read_state": "read",
        "favorite": true,
    })
}

fn stored_page() -> Value {
    json!({
        "analysis_id": ANALYSIS,
        "document_id": "019d3d22-7631-74b0-beb2-98bf7619e5c2",
        "title": "A title",
        "language": "ru",
        "blocks": [
            {"block_id": "b-1", "kind": "heading", "level": 2, "text": "Заголовок",
             "in_context": true, "continues": false},
            {"block_id": "b-2", "kind": "list", "ordered": true,
             "items": [{"depth": 0, "text": "one"}], "in_context": true, "continues": true},
            {"block_id": "b-3", "kind": "table", "header": ["a"], "rows": [["1"]],
             "in_context": false, "continues": false},
            {"block_id": "b-4", "kind": "code", "language": "rust", "text": "\tlet a = 1;",
             "in_context": false, "continues": false},
            {"block_id": "b-5", "kind": "a_later_kind", "a_later_field": 1,
             "in_context": false, "continues": false},
        ],
        "next_offset": 5,
    })
}

async fn harness() -> (TestDatabase, Uuid) {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = seed(harness.pool()).await;
    (harness, user)
}

/// The analysis comes from the tenant of the session, without the members that only the fleet needs.
#[tokio::test]
async fn an_analysis_is_read_for_the_session_user_and_minimized() {
    let (harness, user) = harness().await;
    let (router, calls) = knowledge(user, stored_analysis(), stored_page());
    let (address, task) = stub(router).await;
    let app = app(&harness, &gateway(address));

    let (status, headers, body) = send(&app, read(&format!("/v1/library/items/{ANALYSIS}"))).await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers["cache-control"], "no-store");
    let mut expected = stored_analysis();
    for private in ["owner_context", "prompt_version", "context_builder_version"] {
        expected.as_object_mut().expect("an object").remove(private);
    }
    assert_eq!(body, expected);
    assert_eq!(
        *calls.lock().expect("the calls"),
        [format!("analysis {ANALYSIS} tenant=user%3A{user}")]
    );
    task.abort();
}

/// The canonical form of a time has no zero at the end of its fraction, and no fraction on a whole
/// second.
#[tokio::test]
async fn a_time_with_a_short_fraction_is_read() {
    let (harness, user) = harness().await;
    for time in ["2026-12-24T10:00:00Z", "2026-12-24T10:00:00.12Z"] {
        let mut stored = stored_analysis();
        stored["analyzed_at"] = json!(time);
        let (router, _) = knowledge(user, stored, stored_page());
        let (address, task) = stub(router).await;
        let app = app(&harness, &gateway(address));

        let (status, _, body) = send(&app, read(&format!("/v1/library/items/{ANALYSIS}"))).await;

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["analyzed_at"], time);
        task.abort();
    }
}

/// Every block reaches the reader unchanged, also a kind that this build does not know.
#[tokio::test]
async fn a_document_page_is_passed_without_loss() {
    let (harness, user) = harness().await;
    let (router, calls) = knowledge(user, stored_analysis(), stored_page());
    let (address, task) = stub(router).await;
    let app = app(&harness, &gateway(address));
    let route = format!("/v1/library/items/{ANALYSIS}/document");

    let (status, headers, first) = send(&app, read(&route)).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(first, stored_page());
    let (status, _, _) = send(&app, read(&format!("{route}?offset=5"))).await;
    assert_eq!(status, StatusCode::OK);

    assert_eq!(
        *calls.lock().expect("the calls"),
        [
            format!("document {ANALYSIS} tenant=user%3A{user}&offset=0"),
            format!("document {ANALYSIS} tenant=user%3A{user}&offset=5"),
        ]
    );
    task.abort();
}

/// The analysis of another user and one that does not exist get one answer on both routes.
#[tokio::test]
async fn a_foreign_and_a_missing_analysis_are_the_same_404() {
    let (harness, _) = harness().await;
    let (router, _) = knowledge(Uuid::now_v7(), stored_analysis(), stored_page());
    let (address, task) = stub(router).await;
    let app = app(&harness, &gateway(address));

    for suffix in ["", "/document"] {
        let mut answers = Vec::new();
        for id in [ANALYSIS.to_owned(), Uuid::now_v7().to_string()] {
            let (status, _, body) =
                send(&app, read(&format!("/v1/library/items/{id}{suffix}"))).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
            assert_eq!(body["code"], "platform.resource.not_found");
            answers.push((body["message"].clone(), body["retryable"].clone()));
        }
        assert_eq!(answers[0], answers[1]);
    }
    task.abort();
}

/// A wrong request, a tenant selector and a missing session stop before Knowledge.
#[tokio::test]
async fn a_wrong_request_never_reaches_knowledge() {
    let (harness, user) = harness().await;
    let (router, calls) = knowledge(user, stored_analysis(), stored_page());
    let (address, task) = stub(router).await;
    let app = app(&harness, &gateway(address));

    for uri in [
        "/v1/library/items/not-a-uuid".to_owned(),
        "/v1/library/items/not-a-uuid/document".to_owned(),
        format!("/v1/library/items/{ANALYSIS}?tenant=user:1"),
        format!("/v1/library/items/{ANALYSIS}/document?tenant=user:1"),
        format!("/v1/library/items/{ANALYSIS}/document?offset=-1"),
        format!("/v1/library/items/{ANALYSIS}/document?offset=x"),
    ] {
        let (status, _, body) = send(&app, read(&uri)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert_eq!(body["code"], "platform.request.invalid", "{uri}");
    }
    for suffix in ["", "/document"] {
        let anonymous = Request::builder()
            .uri(format!("/v1/library/items/{ANALYSIS}{suffix}"))
            .body(Body::empty())
            .expect("a request");
        let (status, _, _) = send(&app, anonymous).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert!(calls.lock().expect("the calls").is_empty());
    task.abort();
}

/// An answer outside the contract of Knowledge is a safe 502 and shows nothing of it.
#[tokio::test]
async fn an_answer_outside_the_contract_is_a_safe_502() {
    let (harness, user) = harness().await;
    let marker = "private-upstream-topology";
    let (router, _) = knowledge(
        user,
        json!({"analysis_id": ANALYSIS, "internal": marker}),
        json!({"blocks": [{"kind": "paragraph", "text": marker}]}),
    );
    let (address, task) = stub(router).await;
    let app = app(&harness, &gateway(address));

    for suffix in ["", "/document"] {
        let (status, _, body) =
            send(&app, read(&format!("/v1/library/items/{ANALYSIS}{suffix}"))).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
        assert_eq!(body["code"], "edge.upstream_invalid_response");
        assert!(!body.to_string().contains(marker));
    }
    task.abort();
}

/// A client opens the address of the source, so only a web address leaves Edge.
#[tokio::test]
async fn the_source_address_is_passed_only_when_a_browser_may_open_it() {
    for (stored, expected) in [
        (
            json!("https://example.com/a?b=1"),
            json!("https://example.com/a?b=1"),
        ),
        (json!("http://example.com/"), json!("http://example.com/")),
        (json!("javascript:alert(1)"), Value::Null),
        (json!("file:///etc/passwd"), Value::Null),
        (json!("not an address"), Value::Null),
        (Value::Null, Value::Null),
    ] {
        let (harness, user) = harness().await;
        let mut analysis = stored_analysis();
        analysis["source_url"] = stored.clone();
        let (router, _) = knowledge(user, analysis, stored_page());
        let (address, task) = stub(router).await;
        let app = app(&harness, &gateway(address));

        let (status, _, body) = send(&app, read(&format!("/v1/library/items/{ANALYSIS}"))).await;
        assert_eq!(status, StatusCode::OK, "{stored}: {body}");
        assert_eq!(body["source_url"], expected, "{stored}");
        assert_eq!(body.get("source_url").is_some(), !expected.is_null());
        task.abort();
    }
}

/// A client that shows a record of a provider service finds the analysis of that record.
#[tokio::test]
async fn the_analysis_of_a_source_is_found_for_the_session_user() {
    let (harness, user) = harness().await;
    let found = json!({
        "analysis_id": ANALYSIS,
        "title": "A post",
        "analyzed_at": "2026-12-24T10:00:00Z",
    });
    let (router, calls) = sources(user, found.clone());
    let (address, task) = stub(router).await;
    let app = app(&harness, &gateway(address));
    let route = |family: &str, id: &str| format!("/v1/library/sources/{family}/{id}/analysis");

    let (status, headers, body) = send(&app, read(&route("social", SOURCE))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(body, found);

    let families = [
        "repository",
        "ai_archive_conversation",
        "ai_archive_project",
        "note",
    ];
    for family in families {
        let (status, _, body) = send(&app, read(&route(family, SOURCE))).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["code"], "platform.resource.not_found");
    }
    let asked: Vec<String> = ["social"]
        .iter()
        .chain(&families)
        .map(|family| format!("tenant=user%3A{user}&family={family}&source_id={SOURCE}"))
        .collect();
    assert_eq!(*calls.lock().expect("the calls"), asked);
    task.abort();
}

/// An article has no one identity, so its family is refused like an unknown one.
#[tokio::test]
async fn a_wrong_source_never_reaches_knowledge() {
    let (harness, user) = harness().await;
    let (router, calls) = sources(user, json!({}));
    let (address, task) = stub(router).await;
    let app = app(&harness, &gateway(address));

    for source in [
        format!("article/{SOURCE}/analysis"),
        format!("Social/{SOURCE}/analysis"),
        "social/not-a-uuid/analysis".to_owned(),
        format!("social/{SOURCE}/analysis?tenant=user:1"),
    ] {
        let uri = format!("/v1/library/sources/{source}");
        let (status, _, body) = send(&app, read(&uri)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert_eq!(body["code"], "platform.request.invalid", "{uri}");
    }
    let anonymous = Request::builder()
        .uri(format!("/v1/library/sources/social/{SOURCE}/analysis"))
        .body(Body::empty())
        .expect("a request");
    let (status, _, _) = send(&app, anonymous).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(calls.lock().expect("the calls").is_empty());

    // An answer without its fields is outside the contract.
    let (status, _, body) = send(
        &app,
        read(&format!("/v1/library/sources/social/{SOURCE}/analysis")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["code"], "edge.upstream_invalid_response");
    task.abort();
}
