//! The tags and the collections of the caller (`docs/specs/library-api.md`).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "assertions in a test binary"
)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::Request as Received;
use axum::{Json, Router};
use http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt as _;
use platform_core::config::{GatewayConfig, GatewayRouteClass, GatewayRouteConfig};
use platform_identity::SessionKind;
use platform_persistence::test_support::TestDatabase;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt as _;

mod common_session;

use common_session::{AUDIENCE, CREDENTIAL, app, seed_session, state};

const TAG: &str = "019d3d22-7631-74b0-beb2-98bf7619e5a1";
const COLLECTION: &str = "019d3d22-7631-74b0-beb2-98bf7619e5b1";
const ANALYSIS: &str = "019d3d22-7631-74b0-beb2-98bf7619e5c1";

/// What Knowledge received: `GET <path and query>`, or the body of a command.
type Calls = Arc<Mutex<Vec<Value>>>;

/// Edge in front of a Knowledge stub that gives `answers` one after the other.
struct Harness {
    database: TestDatabase,
    app: Router,
    tenant: String,
    calls: Calls,
    stub: tokio::task::JoinHandle<()>,
}

impl Harness {
    async fn start(answers: Vec<(u16, Value)>) -> Self {
        let database = TestDatabase::create().await.expect("a test database");
        let user = seed_session(database.pool(), CREDENTIAL, AUDIENCE, SessionKind::Browser).await;
        let calls = Calls::default();
        let answers = Arc::new(Mutex::new(answers.into_iter()));
        let seen = Arc::clone(&calls);
        let router = Router::new().fallback(move |request: Received| async move {
            let line = format!("{} {}", request.method(), request.uri());
            let body = request
                .into_body()
                .collect()
                .await
                .expect("a body")
                .to_bytes();
            let call = if line == "POST /internal/user-content/command" {
                serde_json::from_slice(&body).expect("a JSON command")
            } else {
                json!(line)
            };
            seen.lock().expect("the calls").push(call);
            let (status, answer) = answers
                .lock()
                .expect("the answers")
                .next()
                .expect("no more calls than answers");
            (
                StatusCode::from_u16(status).expect("a status"),
                Json(answer),
            )
        });
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback listener");
        let address = listener.local_addr().expect("an address");
        let stub = tokio::spawn(async move {
            axum::serve(listener, router)
                .await
                .expect("the stub serves");
        });
        let mut edge = state(&database);
        edge.gateway = platform_public_api::gateway::Gateway::from_config(&GatewayConfig {
            routes: BTreeMap::from([(
                "knowledge".to_owned(),
                GatewayRouteConfig {
                    prefix: "/v1/k".to_owned(),
                    listener: address,
                    class: Some(GatewayRouteClass::Control),
                    capabilities_path: "/v1/capabilities".to_owned(),
                    archive_receipt_path: "/v1/ai-archives/receipt".to_owned(),
                },
            )]),
            ..GatewayConfig::default()
        });
        Self {
            database,
            app: app(edge),
            tenant: format!("user:{user}"),
            calls,
            stub,
        }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/v1/library/{path}"))
            .header("authorization", format!("Bearer {CREDENTIAL}"))
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .expect("a request");
        let response = self.app.clone().oneshot(request).await.expect("a response");
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.expect("a body").to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (parts.status, parts.headers, body)
    }

    /// The calls so far, and no more of them.
    fn calls(&self) -> Vec<Value> {
        std::mem::take(&mut *self.calls.lock().expect("the calls"))
    }

    /// A command of Knowledge for the caller, with `fields`.
    fn command(&self, operation: &str, mut fields: Value) -> Value {
        fields["operation"] = json!(operation);
        fields["tenant"] = json!(self.tenant);
        fields
    }

    async fn finish(self) {
        self.stub.abort();
        self.database.cleanup().await.expect("cleanup");
    }
}

/// Each write is one command of Knowledge for the tenant of the session.
#[tokio::test]
async fn a_write_is_one_command_for_the_caller() {
    let target = json!({"Analysis": ANALYSIS});
    let cases = [
        (
            Method::POST,
            "tags".to_owned(),
            Some(json!({"name": " Rust "})),
            json!({"tag_id": TAG}),
            (201, json!({"tag_id": TAG, "name": "Rust"})),
            ("create_tag", json!({"name": "Rust"})),
        ),
        (
            Method::PATCH,
            format!("tags/{TAG}"),
            Some(json!({"name": "rust"})),
            json!({}),
            (204, Value::Null),
            ("rename_tag", json!({"tag_id": TAG, "name": "rust"})),
        ),
        (
            Method::DELETE,
            format!("tags/{TAG}"),
            None,
            json!({}),
            (204, Value::Null),
            ("delete_tag", json!({"tag_id": TAG})),
        ),
        (
            Method::PUT,
            format!("items/{ANALYSIS}/tags/{TAG}"),
            None,
            json!({}),
            (204, Value::Null),
            (
                "tag_analysis",
                json!({"tag_id": TAG, "output_id": ANALYSIS}),
            ),
        ),
        (
            Method::DELETE,
            format!("items/{ANALYSIS}/tags/{TAG}"),
            None,
            json!({}),
            (204, Value::Null),
            (
                "untag_analysis",
                json!({"tag_id": TAG, "output_id": ANALYSIS}),
            ),
        ),
        (
            Method::POST,
            "collections".to_owned(),
            Some(json!({"name": "Later"})),
            json!({"collection_id": COLLECTION}),
            (201, json!({"collection_id": COLLECTION, "name": "Later"})),
            ("create_collection", json!({"name": "Later"})),
        ),
        (
            Method::PATCH,
            format!("collections/{COLLECTION}"),
            Some(json!({"name": "Soon"})),
            json!({}),
            (204, Value::Null),
            (
                "rename_collection",
                json!({"collection_id": COLLECTION, "name": "Soon"}),
            ),
        ),
        (
            Method::DELETE,
            format!("collections/{COLLECTION}"),
            None,
            json!({}),
            (204, Value::Null),
            ("delete_collection", json!({"collection_id": COLLECTION})),
        ),
        (
            Method::DELETE,
            format!("collections/{COLLECTION}/items/{ANALYSIS}"),
            None,
            json!({}),
            (204, Value::Null),
            (
                "remove_collection_item",
                json!({"collection_id": COLLECTION, "target": target}),
            ),
        ),
    ];
    let harness = Harness::start(cases.iter().map(|case| (200, case.3.clone())).collect()).await;

    for (method, path, body, _, (status, answer), (operation, fields)) in cases {
        let (got, headers, body) = harness.send(method, &path, body).await;
        assert_eq!((got.as_u16(), body), (status, answer), "{operation}");
        assert_eq!(headers["cache-control"], "no-store", "{operation}");
        assert_eq!(
            harness.calls(),
            [harness.command(operation, fields)],
            "{operation}"
        );
    }
    harness.finish().await;
}

/// An item is added, and one that is there already is moved or left alone, so a client can repeat
/// the request.
#[tokio::test]
async fn putting_an_item_adds_it_or_moves_it() {
    let conflict = (409, json!({"error": "user_content_conflict"}));
    let added = (
        200,
        json!({"item": {"position": 0, "target": {"Analysis": ANALYSIS}}}),
    );
    let harness = Harness::start(vec![
        added,
        conflict.clone(),
        conflict,
        (200, json!({})),
        (400, json!({"error": "invalid_user_content"})),
    ])
    .await;
    let path = format!("collections/{COLLECTION}/items/{ANALYSIS}");
    let place = |position: Value| {
        json!({
            "collection_id": COLLECTION,
            "target": {"Analysis": ANALYSIS},
            "position": position,
        })
    };
    let add = |position| harness.command("add_collection_item", place(position));

    let (status, _, _) = harness.send(Method::PUT, &path, Some(json!({}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(harness.calls(), [add(Value::Null)]);

    // It is there, and the caller names no place.
    let (status, _, _) = harness.send(Method::PUT, &path, Some(json!({}))).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(harness.calls(), [add(Value::Null)]);

    // It is there, and the caller names a place.
    let to = Some(json!({"position": 2}));
    let (status, _, _) = harness.send(Method::PUT, &path, to.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        harness.calls(),
        [
            add(json!(2)),
            harness.command(
                "move_collection_item",
                json!({
                    "collection_id": COLLECTION,
                    "target": {"Analysis": ANALYSIS},
                    "destination": 2,
                })
            )
        ]
    );

    // Knowledge alone knows where the end is.
    let (status, _, body) = harness.send(Method::PUT, &path, to).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "platform.request.invalid");
    harness.finish().await;
}

/// The three lists hold only what their contract names, for the tenant of the session.
#[tokio::test]
async fn a_list_is_a_minimized_page_of_the_caller() {
    let tag = json!({"tag_id": TAG, "name": "Rust", "item_count": 3});
    let collection = json!({
        "collection_id": COLLECTION,
        "name": "Later",
        "item_count": 2,
        "updated_at": "2026-12-24T10:00:00.123456Z",
    });
    // The canonical form of a time has no zero at the end of its fraction.
    let at = |time: &str| {
        let mut other = collection.clone();
        other["updated_at"] = json!(time);
        other
    };
    let whole = at("2026-12-24T10:00:00Z");
    let short = at("2026-12-24T10:00:00.12Z");
    let item = json!({
        "position": 0,
        "analysis_id": ANALYSIS,
        "document_id": "document-1",
        "title": "A title",
        "read_state": "unread",
    });
    // An item that names a source revision has no analysis yet.
    let source = json!({
        "position": 1,
        "analysis_id": null,
        "document_id": "document-2",
        "title": null,
        "read_state": null,
    });
    let stored = |mut item: Value| {
        item["target"] = json!({"Source": "must-not-cross-edge"});
        item
    };
    let page = |items: Value| (200, json!({"items": items, "has_more": true}));
    let (_, mut collection_page) = page(json!([stored(item.clone()), stored(source.clone())]));
    collection_page["name"] = json!("Later");
    collection_page["item_count"] = json!(12);
    let harness = Harness::start(vec![
        page(json!([tag])),
        page(json!([collection, whole, short])),
        (200, collection_page),
    ])
    .await;

    let lists = [
        ("tags".to_owned(), "tags?", json!([tag])),
        (
            "collections".to_owned(),
            "collections?",
            json!([collection, whole, short]),
        ),
        (
            format!("collections/{COLLECTION}"),
            &*format!("collection?collection_id={COLLECTION}&"),
            json!([item, source]),
        ),
    ]
    .map(|(path, internal, items)| (path, internal.to_owned(), items));
    let tenant = harness.tenant.replace(':', "%3A");
    for (path, internal, items) in lists {
        let (status, headers, body) = harness
            .send(Method::GET, &format!("{path}?limit=2&offset=4"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert_eq!(headers["cache-control"], "no-store");
        let mut expected = json!({"items": items, "limit": 2, "offset": 4, "has_more": true});
        // The page of one collection names it, so a client that opens a link needs no second call.
        if path.starts_with("collections/") {
            expected["name"] = json!("Later");
            expected["item_count"] = json!(12);
        }
        assert_eq!(body, expected, "{path}");
        assert_eq!(
            harness.calls(),
            [json!(format!(
                "GET /internal/user-content/{internal}tenant={tenant}&limit=2&offset=4"
            ))],
        );
    }
    harness.finish().await;
}

/// What another user has and what does not exist get one 404.
#[tokio::test]
async fn an_absent_or_foreign_target_is_the_same_404() {
    let absent = (404, json!({"error": "user_content_not_found"}));
    let name = || Some(json!({"name": "Rust"}));
    refused(
        &absent,
        (404, "platform.resource.not_found"),
        vec![
            (Method::GET, format!("collections/{COLLECTION}"), None),
            (Method::PATCH, format!("tags/{TAG}"), name()),
            (Method::DELETE, format!("collections/{COLLECTION}"), None),
            (Method::PUT, format!("items/{ANALYSIS}/tags/{TAG}"), None),
            (
                Method::PUT,
                format!("collections/{COLLECTION}/items/{ANALYSIS}"),
                Some(json!({})),
            ),
        ],
    )
    .await;
}

/// A used name and a full analysis are different conflicts, because the user solves them differently.
#[tokio::test]
async fn a_used_name_and_a_full_analysis_have_their_own_codes() {
    let conflict = (409, json!({"error": "user_content_conflict"}));
    let name = || Some(json!({"name": "Rust"}));
    refused(
        &conflict,
        (409, "platform.library.name_taken"),
        vec![
            (Method::POST, "tags".to_owned(), name()),
            (Method::PATCH, format!("tags/{TAG}"), name()),
            (Method::POST, "collections".to_owned(), name()),
            (Method::PATCH, format!("collections/{COLLECTION}"), name()),
        ],
    )
    .await;
    refused(
        &conflict,
        (409, "platform.library.tag_limit_reached"),
        vec![(Method::PUT, format!("items/{ANALYSIS}/tags/{TAG}"), None)],
    )
    .await;
}

/// A failure of Knowledge shows nothing of it.
#[tokio::test]
async fn a_failure_of_knowledge_is_a_safe_502() {
    refused(
        &(500, json!({"error": "user_content_unavailable"})),
        (502, "edge.upstream_invalid_response"),
        vec![
            (Method::GET, "tags".to_owned(), None),
            (Method::DELETE, format!("tags/{TAG}"), None),
        ],
    )
    .await;
}

/// Each request asks Knowledge once, which gives `answer`, and gets the status and the code.
async fn refused(
    answer: &(u16, Value),
    expected: (u16, &str),
    requests: Vec<(Method, String, Option<Value>)>,
) {
    let harness = Harness::start(vec![answer.clone(); requests.len()]).await;
    for (method, path, body) in requests {
        let (status, _, body) = harness.send(method.clone(), &path, body).await;
        assert_eq!(
            (status.as_u16(), body["code"].as_str()),
            (expected.0, Some(expected.1)),
            "{method} {path}"
        );
        assert_eq!(harness.calls().len(), 1, "{method} {path}");
    }
    harness.finish().await;
}

/// A wrong request stops before Knowledge.
#[tokio::test]
async fn a_wrong_request_never_reaches_knowledge() {
    let harness = Harness::start(Vec::new()).await;
    let name = |name: &str| Some(json!({"name": name}));
    let item = format!("collections/{COLLECTION}/items/{ANALYSIS}");
    for (method, path, body) in [
        (Method::POST, "tags", name("  ")),
        (Method::POST, "tags", name(&"x".repeat(129))),
        (Method::POST, "tags", name("a\0b")),
        (
            Method::POST,
            "tags",
            Some(json!({"name": "a", "tenant": "user:1"})),
        ),
        (Method::POST, "tags", None),
        (Method::POST, "collections", name(&"x".repeat(257))),
        (Method::PATCH, "tags/not-a-uuid", name("a")),
        (Method::DELETE, "tags/not-a-uuid", None),
        (Method::GET, "collections/not-a-uuid", None),
        (Method::PUT, &item, Some(json!({"position": -1}))),
        (Method::PUT, &item, Some(json!({"tenant": "user:1"}))),
        (Method::GET, "tags?limit=0", None),
        (Method::GET, "tags?limit=101", None),
        (Method::GET, "collections?offset=-1", None),
        (Method::GET, "collections?tenant=user:1", None),
    ] {
        let (status, _, answer) = harness.send(method.clone(), path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {path}: {answer}");
        assert_eq!(answer["code"], "platform.request.invalid", "{path}");
    }
    let anonymous = Request::builder()
        .uri("/v1/library/tags")
        .body(Body::empty())
        .expect("a request");
    let response = harness
        .app
        .clone()
        .oneshot(anonymous)
        .await
        .expect("a response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(harness.calls(), Vec::<Value>::new());
    harness.finish().await;
}

/// A search with a tag asks Knowledge for that tag.
#[tokio::test]
async fn a_search_can_name_a_tag() {
    let harness = Harness::start(vec![(200, json!({"results": [], "has_more": false}))]).await;
    let (status, _, body) = harness
        .send(Method::GET, &format!("search?tag_id={TAG}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let tenant = harness.tenant.replace(':', "%3A");
    assert_eq!(
        harness.calls(),
        [json!(format!(
            "GET /internal/search?tenant={tenant}&tag_id={TAG}&limit=25&offset=0"
        ))]
    );
    let (status, _, _) = harness
        .send(Method::GET, "search?tag_id=not-a-uuid", None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    harness.finish().await;
}
