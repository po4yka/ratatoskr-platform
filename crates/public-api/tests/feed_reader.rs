//! The client for the feed reader of the extractor, against a stub that answers as
//! `docs/specs/feed-reader.md` of `ratatoskr-extractor` says.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "assertions in a test binary"
)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::routing::post;
use http::{HeaderMap, StatusCode};
use platform_feeds::{FeedReader as _, ReadError, ReadOutcome, ReadRequest, Validators};
use platform_public_api::feed_reader::FeedReaderClient;
use platform_public_api::gateway::Gateway;
use serde_json::{Value, json};

use platform_core::RuntimeRole;
use platform_http::RuntimeState;
use platform_public_api::ApiState;

const SECRET: &str = "feed-reader-secret-0123456789-0123456789";

#[derive(Clone, Default)]
struct Stub {
    answer: Arc<Mutex<(StatusCode, String)>>,
    asked: Arc<Mutex<Vec<Value>>>,
}

impl Stub {
    fn answer(&self, status: StatusCode, body: &Value) {
        *self.answer.lock().unwrap() = (status, body.to_string());
    }
}

/// The order of the extractor: the secret, then the body, then the read.
async fn serve(State(stub): State<Stub>, headers: HeaderMap, body: Bytes) -> (StatusCode, String) {
    if headers["authorization"] != format!("Bearer {SECRET}") {
        return (StatusCode::UNAUTHORIZED, String::new());
    }
    let Ok(question) = serde_json::from_slice(&body) else {
        return (StatusCode::BAD_REQUEST, String::new());
    };
    stub.asked.lock().unwrap().push(question);
    stub.answer.lock().unwrap().clone()
}

async fn start(stub: &Stub) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/internal/feeds/read", post(serve))
        .route("/internal/library/removed-addresses/check", post(serve))
        .with_state(stub.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, task)
}

fn client(address: SocketAddr, secret: &str) -> FeedReaderClient {
    FeedReaderClient::new(Gateway::disabled(), address, secret.into())
}

async fn read(client: &FeedReaderClient, validators: &Validators) -> ReadOutcome {
    client
        .read(ReadRequest {
            address: "https://example.test/feed",
            validators,
        })
        .await
}

fn validators() -> Validators {
    Validators {
        etag: Some("W/\"1\"".to_owned()),
        last_modified: Some("Sat, 26 Dec 2026 10:00:00 GMT".to_owned()),
    }
}

#[tokio::test]
async fn a_feed_comes_back_with_its_entries_and_validators() {
    let stub = Stub::default();
    let (address, _task) = start(&stub).await;
    let client = client(address, SECRET);
    let mut answer = json!({
        "result": "feed",
        "feed": {"url": "https://example.test/new", "format": "atom", "title": "Example",
                 "site_url": "https://example.test/", "moved_permanently": true},
        "validators": {"etag": "W/\"1\"", "last_modified": "Sat, 26 Dec 2026 10:00:00 GMT"},
        "refresh_hint_seconds": 1800,
        "entries": [
            {"id": "a", "url": "https://example.test/a", "title": "A",
             "published_at": "2026-12-26T10:00:00Z", "updated_at": "2026-12-26T11:00:00Z"},
            {"id": "b", "url": "https://example.test/b", "updated_at": "2026-12-26T09:00:00Z"},
            {"id": "c", "url": "https://example.test/c"}
        ],
        "truncated": true,
        "skipped": 2
    });
    stub.answer(StatusCode::OK, &answer);
    let ReadOutcome::Read(document) = read(&client, &Validators::default()).await else {
        panic!("a feed");
    };
    assert_eq!(
        document.moved_to.as_deref(),
        Some("https://example.test/new")
    );
    assert_eq!(document.title.as_deref(), Some("Example"));
    assert_eq!(document.site_url.as_deref(), Some("https://example.test/"));
    assert_eq!(document.validators, validators());
    assert_eq!(document.wait, Some(jiff::SignedDuration::from_mins(30)));
    assert!(document.truncated);
    let dates: Vec<_> = document
        .entries
        .iter()
        .map(|entry| {
            (
                entry.id.as_str(),
                entry.published_at.map(|at| at.to_string()),
            )
        })
        .collect();
    assert_eq!(
        dates,
        [
            ("a", Some("2026-12-26T10:00:00Z".to_owned())),
            ("b", Some("2026-12-26T09:00:00Z".to_owned())),
            ("c", None),
        ]
    );

    // A redirect that is not for good does not move the feed.
    answer["feed"]["moved_permanently"] = json!(false);
    stub.answer(StatusCode::OK, &answer);
    let ReadOutcome::Read(document) = read(&client, &validators()).await else {
        panic!("a feed");
    };
    assert_eq!(document.moved_to, None);

    let address = "https://example.test/feed";
    assert_eq!(
        *stub.asked.lock().unwrap(),
        [
            json!({"url": address}),
            json!({"url": address, "etag": "W/\"1\"",
                   "last_modified": "Sat, 26 Dec 2026 10:00:00 GMT"}),
        ]
    );
}

#[tokio::test]
async fn the_other_answers_keep_their_meaning() {
    let stub = Stub::default();
    let (address, _task) = start(&stub).await;
    let client = client(address, SECRET);

    stub.answer(
        StatusCode::OK,
        &json!({"result": "not_modified", "validators": {"etag": "W/\"1\"",
                "last_modified": "Sat, 26 Dec 2026 10:00:00 GMT"}}),
    );
    assert_eq!(
        read(&client, &validators()).await,
        ReadOutcome::Unchanged {
            validators: validators(),
            wait: None
        }
    );

    stub.answer(
        StatusCode::OK,
        &json!({"result": "feeds_found", "feeds": [
            {"url": "https://example.test/posts", "title": "Posts", "format": "rss"},
            {"url": "https://example.test/comments"}]}),
    );
    let ReadOutcome::Found(found) = read(&client, &validators()).await else {
        panic!("two feeds");
    };
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].title.as_deref(), Some("Posts"));

    for (class, status, error) in [
        ("url_invalid", None, ReadError::AddressDenied),
        ("address_denied", None, ReadError::AddressDenied),
        ("not_a_feed", None, ReadError::NoFeed),
        ("unsafe_document", None, ReadError::Unreadable),
        ("malformed", None, ReadError::Unreadable),
        ("too_large", None, ReadError::TooLarge),
        ("dns", None, ReadError::Unreachable),
        ("transport", None, ReadError::Unreachable),
        ("timeout", None, ReadError::Unreachable),
        ("redirect", None, ReadError::Unreachable),
        ("a_word_of_tomorrow", None, ReadError::Unreachable),
        ("http_status", Some(403), ReadError::Refused),
        ("http_status", Some(404), ReadError::NotFound),
        ("http_status", Some(410), ReadError::Gone),
        ("http_status", Some(429), ReadError::RateLimited),
        ("http_status", Some(503), ReadError::Unreachable),
    ] {
        stub.answer(
            StatusCode::OK,
            &json!({"result": "failed", "class": class, "status": status,
                    "retry_after_seconds": 90}),
        );
        assert_eq!(
            read(&client, &Validators::default()).await,
            ReadOutcome::Failed {
                error,
                retry_after: Some(jiff::SignedDuration::from_secs(90))
            },
            "{class} {status:?}"
        );
    }
}

/// A feed must not pay for a problem of the extractor, and one bad request must not stop the others.
#[tokio::test]
async fn a_problem_of_the_extractor_is_no_failure_of_the_feed() {
    let stub = Stub::default();
    let (address, task) = start(&stub).await;
    let right = client(address, SECRET);
    for status in [
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::NOT_FOUND,
        StatusCode::INTERNAL_SERVER_ERROR,
    ] {
        stub.answer(status, &json!({"error": "busy"}));
        let outcome = read(&right, &Validators::default()).await;
        assert_eq!(outcome, ReadOutcome::ReaderUnavailable, "{status}");
    }
    let wrong = client(address, "another-secret-0123456789-0123456789");
    let outcome = read(&wrong, &Validators::default()).await;
    assert_eq!(outcome, ReadOutcome::ReaderUnavailable);

    for (status, body) in [
        (StatusCode::BAD_REQUEST, json!({"error": "invalid_request"})),
        (StatusCode::OK, json!({"result": "a_word_of_tomorrow"})),
        (StatusCode::OK, json!("x".repeat(2 * 1024 * 1024))),
    ] {
        stub.answer(status, &body);
        let outcome = read(&right, &Validators::default()).await;
        assert!(
            matches!(outcome, ReadOutcome::Failed { .. }),
            "{status}: {outcome:?}"
        );
    }

    task.abort();
    task.await.expect_err("the stub is aborted");
    let outcome = read(&right, &Validators::default()).await;
    assert_eq!(outcome, ReadOutcome::ReaderUnavailable);
}

/// `feeds.manage` follows the last probe. The probe reads no feed.
#[tokio::test]
async fn the_capability_follows_the_last_probe() {
    let harness = platform_persistence::test_support::TestDatabase::create()
        .await
        .expect("a test database");
    let offered = |state: &ApiState| {
        platform_core::Capability::FeedsManage
            .requires()
            .is_met(&state.deployment())
    };
    let stub = Stub::default();
    let (address, task) = start(&stub).await;
    let health = Arc::new(RuntimeState::new(RuntimeRole::Edge));
    let mut state = ApiState::new(harness.database.clone(), "edge", health, true);
    state.health.set_database_reachable(true);
    state.refresh_feed_reader().await;
    assert!(!offered(&state), "no reader is configured");

    state.feed_reader = Some(Arc::new(client(address, SECRET)));
    assert!(!offered(&state), "nobody has probed the reader yet");
    state.refresh_feed_reader().await;
    assert!(offered(&state));
    assert!(stub.asked.lock().unwrap().is_empty());

    state.bus_configured = false;
    assert!(!offered(&state), "a capture needs the bus");
    state.bus_configured = true;

    task.abort();
    task.await.expect_err("the stub is aborted");
    state.refresh_feed_reader().await;
    assert!(!offered(&state), "nobody listens");

    let (address, _task) = start(&stub).await;
    state.feed_reader = Some(Arc::new(client(
        address,
        "another-secret-0123456789-012345",
    )));
    state.refresh_feed_reader().await;
    assert!(!offered(&state), "the secret is wrong");
    harness.cleanup().await.expect("cleanup");
}

#[tokio::test]
async fn the_extractor_says_whether_the_user_deleted_a_page() {
    let stub = Stub::default();
    let (address, _task) = start(&stub).await;
    let reader = client(address, SECRET);
    let owner = uuid::Uuid::now_v7();
    let page = "https://example.test/page";
    for (status, body, expected) in [
        (StatusCode::OK, json!({"removed": true}), Some(true)),
        (StatusCode::OK, json!({"removed": false}), Some(false)),
        // An older extractor deletes nothing, and an address that it refuses was never captured.
        (StatusCode::NOT_FOUND, json!({}), Some(false)),
        (StatusCode::BAD_REQUEST, json!({}), Some(false)),
        (StatusCode::OK, json!({}), None),
        (StatusCode::SERVICE_UNAVAILABLE, json!({}), None),
    ] {
        stub.answer(status, &body);
        assert_eq!(reader.is_removed(owner, page).await, expected, "{status}");
    }
    let question = json!({"tenant": format!("user:{owner}"), "url": page});
    assert_eq!(stub.asked.lock().unwrap()[0], question);
    let stranger = client(address, "another-secret-0123456789-0123456789");
    assert_eq!(stranger.is_removed(owner, page).await, None);
}
