//! Questions to the own library (`docs/specs/library-questions.md`).

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::response::{IntoResponse as _, Response};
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
const CREDENTIAL: &str = "asker-credential-00000000000000";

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

fn request(method: &str, uri: &str, key: Option<&str>, body: Option<&Value>) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {CREDENTIAL}"))
        .header("content-type", "application/json");
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    request
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .expect("a request")
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let response = app.clone().oneshot(request).await.expect("a response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("a response body")
        .to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, body)
}

/// What Knowledge was asked: the method with the path and the query, and the body.
type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// A Knowledge that gives one answer to everything.
async fn knowledge(
    status: StatusCode,
    answer: Value,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>, Calls) {
    let calls = Calls::default();
    let seen = Arc::clone(&calls);
    let router = Router::new().fallback(move |request: axum::extract::Request| async move {
        let line = format!("{} {}", request.method(), request.uri());
        let bytes = request.into_body().collect().await.expect("a body");
        let body = serde_json::from_slice(&bytes.to_bytes()).unwrap_or(Value::Null);
        seen.lock().expect("the calls").push((line, body));
        if status == StatusCode::NO_CONTENT {
            status.into_response()
        } else {
            let answer: Response = (status, Json(answer)).into_response();
            answer
        }
    });
    let (address, task) = stub(router).await;
    (address, task, calls)
}

const QUESTION: &str = "019d3d22-7631-74b0-beb2-98bf7619e5f1";
const ROUTE: &str = "/v1/library/questions";

/// An answered question in the shape of `docs/specs/library-questions.md` of the Knowledge service.
fn answered() -> Value {
    json!({
        "question_id": QUESTION,
        "question": "Что я читал о Rust?",
        "families": ["article"],
        "state": "answered",
        "asked_at": "2026-12-26T10:00:00.5Z",
        "finished_at": "2026-12-26T10:00:04Z",
        "search": "hybrid",
        "answer": {
            "statements": [{"text": "One thing.", "passages": [2]}],
            "passages": [{
                "number": 2,
                "analysis_id": "019d3d22-7631-74b0-beb2-98bf7619e5c1",
                "block_id": "b-1",
                "family": "article",
                "title": "A title",
                "date": "2026-12-24",
                "text": "One <b>thing</b>.",
            }],
        },
        "tenant_ref": "must-not-cross-edge",
    })
}

/// The same question as a client sees it: the date has a name that says what it is.
fn shown() -> Value {
    let mut shown = answered();
    shown
        .as_object_mut()
        .expect("an object")
        .remove("tenant_ref");
    let passage = &mut shown["answer"]["passages"][0];
    passage["added_on"] = passage["date"].take();
    passage.as_object_mut().expect("an object").remove("date");
    shown
}

/// A client is generated from the schemas, so they have the names that Edge writes.
#[test]
fn the_schemas_have_the_public_names() {
    use platform_public_api::library_questions::{LibraryPassage, LibraryQuestionPage};
    let passage = schemars::schema_for!(LibraryPassage).to_value();
    assert!(passage["properties"].get("added_on").is_some());
    assert!(passage["properties"].get("date").is_none());
    let page = schemars::schema_for!(LibraryQuestionPage).to_value();
    assert!(page["properties"].get("items").is_some());
    assert!(page["properties"].get("questions").is_none());
}

/// The user and the key decide the identity, so a repeat is the same question and Platform keeps nothing.
#[tokio::test]
async fn a_question_goes_to_knowledge_with_an_identity_from_the_key() {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = seed(harness.pool()).await;
    let (address, task, calls) = knowledge(StatusCode::ACCEPTED, answered()).await;
    let app = app(&harness, &gateway(address));
    let body = json!({"question": " Что я читал о Rust? ", "families": ["article"]});

    for key in ["key-1", "key-1", "key-2"] {
        let (status, headers, answer) =
            send(&app, request("POST", ROUTE, Some(key), Some(&body))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(answer, shown());
    }

    let calls = calls.lock().expect("the calls").clone();
    assert!(
        calls
            .iter()
            .all(|(line, _)| line == "POST /internal/questions")
    );
    assert_eq!(calls[0].1["tenant"], format!("user:{user}"));
    assert_eq!(calls[0].1["question"], "Что я читал о Rust?");
    assert_eq!(calls[0].1["families"], json!(["article"]));
    // The rule that the specification gives, so another build makes the same identity.
    let namespace = Uuid::parse_str("8f053d11-3522-419f-ad10-7c2b46b2953e").expect("a UUID");
    let expected = Uuid::new_v5(&namespace, &[user.as_bytes().as_slice(), b"key-1"].concat());
    assert_eq!(calls[0].1["question_id"], expected.to_string());
    assert_eq!(calls[1], calls[0]);
    assert_ne!(calls[2].1["question_id"], calls[0].1["question_id"]);
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_wrong_question_never_reaches_knowledge() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let (address, task, calls) = knowledge(StatusCode::ACCEPTED, answered()).await;
    let app = app(&harness, &gateway(address));

    let (status, _, body) = send(
        &app,
        request("POST", ROUTE, None, Some(&json!({"question": "What?"}))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "platform.request.idempotency_key_required");
    for wrong in [
        json!({}),
        json!({"question": "  "}),
        json!({"question": "a\u{0}b"}),
        json!({"question": "я".repeat(1001)}),
        json!({"question": "What?", "families": ["mail"]}),
        json!({"question": "What?", "tenant": "user:other"}),
    ] {
        let (status, _, body) = send(&app, request("POST", ROUTE, Some("k"), Some(&wrong))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{wrong}");
        assert_eq!(body["code"], "platform.request.invalid");
    }
    for (method, uri) in [
        ("GET", format!("{ROUTE}?limit=0")),
        ("GET", format!("{ROUTE}?limit=51")),
        ("GET", format!("{ROUTE}?tenant=user:other")),
        ("GET", format!("{ROUTE}?cursor={}", "c".repeat(257))),
        ("GET", format!("{ROUTE}/none")),
        ("GET", format!("{ROUTE}/{QUESTION}?tenant=user:other")),
        ("DELETE", format!("{ROUTE}/none")),
    ] {
        let (status, _, _) = send(&app, request(method, &uri, None, None)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri}");
    }
    assert!(calls.lock().expect("the calls").is_empty());
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// Asking costs money, so it has a bound of its own. Reading an answer again and again does not use it.
#[tokio::test]
async fn asking_has_a_tighter_bound_than_reading() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let (address, task, calls) = knowledge(StatusCode::OK, answered()).await;
    let app = app(&harness, &gateway(address));
    let body = json!({"question": "What?"});
    let uri = format!("{ROUTE}/{QUESTION}");

    for number in 0..10 {
        let key = format!("key-{number}");
        let (status, _, _) = send(&app, request("POST", ROUTE, Some(&key), Some(&body))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    let (status, headers, refused) =
        send(&app, request("POST", ROUTE, Some("key-10"), Some(&body))).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused["code"], "platform.limit.rate_exceeded");
    assert!(headers.contains_key("retry-after"));
    assert_eq!(calls.lock().expect("the calls").len(), 10);
    // One minute of a client that asks every second.
    for _ in 0..60 {
        let (status, _, _) = send(&app, request("GET", &uri, None, None)).await;
        assert_eq!(status, StatusCode::OK);
    }
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn a_question_is_read_listed_and_deleted_for_its_user() {
    let harness = TestDatabase::create().await.expect("a test database");
    let user = seed(harness.pool()).await;
    let uri = format!("{ROUTE}/{QUESTION}");

    let (address, task, calls) = knowledge(StatusCode::OK, answered()).await;
    let (status, headers, body) = send(
        &app(&harness, &gateway(address)),
        request("GET", &uri, None, None),
    )
    .await;
    assert_eq!((status, body), (StatusCode::OK, shown()));
    assert_eq!(headers["cache-control"], "no-store");
    let expected = format!("GET /internal/questions/{QUESTION}?tenant=user%3A{user}");
    assert_eq!(calls.lock().expect("the calls")[0].0, expected);
    task.abort();

    // An entry of the list has no passages. A reason and a state of a later Knowledge pass.
    let mut entry = answered();
    entry["answer"]
        .as_object_mut()
        .expect("an object")
        .remove("passages");
    let failed = json!({
        "question_id": QUESTION, "question": "Why?", "families": [], "state": "failed",
        "asked_at": "2026-12-26T10:00:00Z", "finished_at": "2026-12-26T10:00:01Z",
        "failure": {"reason": "limit_reached", "retry_at": "2026-12-27T00:00:00Z"},
    });
    let mut later = failed.clone();
    later["failure"] = json!({"reason": "a_later_reason"});
    later["state"] = json!("a_later_state");
    let page = json!({"questions": [entry, failed, later], "next_cursor": "17.a b&c"});
    let (address, task, calls) = knowledge(StatusCode::OK, page).await;
    let (status, headers, body) = send(
        &app(&harness, &gateway(address)),
        request(
            "GET",
            &format!("{ROUTE}?limit=3&cursor=16.x%26y"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(body["next_cursor"], "17.a b&c");
    assert_eq!(
        body["items"][0]["answer"]["statements"][0]["text"],
        "One thing."
    );
    assert!(body["items"][0]["answer"].get("passages").is_none());
    assert_eq!(body["items"][1], failed);
    assert_eq!(body["items"][2], later);
    let expected = format!("GET /internal/questions?tenant=user%3A{user}&limit=3&cursor=16.x%26y");
    assert_eq!(calls.lock().expect("the calls")[0].0, expected);
    task.abort();

    let (address, task, calls) = knowledge(StatusCode::NO_CONTENT, Value::Null).await;
    let (status, headers, _) = send(
        &app(&harness, &gateway(address)),
        request("DELETE", &uri, None, None),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(headers["cache-control"], "no-store");
    let expected = format!("DELETE /internal/questions/{QUESTION}?tenant=user%3A{user}");
    assert_eq!(calls.lock().expect("the calls")[0].0, expected);
    task.abort();
    harness.cleanup().await.expect("cleanup");
}

/// The longest page that Knowledge can give. A smaller bound would hide it and everything behind it.
#[tokio::test]
async fn a_full_page_of_the_longest_questions_passes() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    for letter in ["я", "😀"] {
        let mut entry = answered();
        entry["question"] = json!(letter.repeat(1000));
        let statement = json!({"text": letter.repeat(400), "passages": [1, 2, 3, 4]});
        entry["answer"] = json!({"statements": vec![statement; 6]});
        let page = json!({"questions": vec![entry; 50], "next_cursor": "17.a"});
        let (address, task, _) = knowledge(StatusCode::OK, page).await;
        let (status, _, body) = send(
            &app(&harness, &gateway(address)),
            request("GET", &format!("{ROUTE}?limit=50"), None, None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{letter}");
        assert_eq!(body["items"].as_array().map(Vec::len), Some(50));
        task.abort();
    }
    harness.cleanup().await.expect("cleanup");
}

/// Each refusal of Knowledge has one public code, and its body never crosses Edge.
#[tokio::test]
async fn a_refusal_of_knowledge_has_a_public_code() {
    let harness = TestDatabase::create().await.expect("a test database");
    seed(harness.pool()).await;
    let one = format!("{ROUTE}/{QUESTION}");
    let ask = json!({"question": "What?"});
    for (method, uri, refusal, status, code) in [
        ("POST", ROUTE, 400, 400, "platform.request.invalid"),
        (
            "POST",
            ROUTE,
            409,
            409,
            "platform.request.idempotency_conflict",
        ),
        (
            "POST",
            ROUTE,
            429,
            429,
            "platform.library.open_question_limit_reached",
        ),
        ("POST", ROUTE, 503, 503, "edge.upstream_unavailable"),
        ("POST", ROUTE, 500, 502, "edge.upstream_invalid_response"),
        ("GET", ROUTE, 400, 400, "platform.request.invalid"),
        ("GET", ROUTE, 503, 503, "edge.upstream_unavailable"),
        ("GET", &one, 404, 404, "platform.resource.not_found"),
        ("GET", &one, 503, 503, "edge.upstream_unavailable"),
        ("DELETE", &one, 503, 503, "edge.upstream_unavailable"),
        ("DELETE", &one, 500, 502, "edge.upstream_invalid_response"),
    ] {
        let refusal = StatusCode::from_u16(refusal).expect("a status");
        let (address, task, _) = knowledge(refusal, json!({"error": "private_word"})).await;
        let (public, _, body) = send(
            &app(&harness, &gateway(address)),
            request(method, uri, Some("key"), Some(&ask)),
        )
        .await;
        assert_eq!(public.as_u16(), status, "{method} {uri} {refusal}");
        assert_eq!(body["code"], code, "{method} {uri} {refusal}");
        assert!(!body.to_string().contains("private_word"));
        task.abort();
    }
    harness.cleanup().await.expect("cleanup");
}
